use std::{
    collections::HashSet,
    fs::File,
    io::Read,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use futty_core::{AssetKind, Camera};
use futty_render::{Renderer, Targets, draw_objects};
use futty_runtime::{FIXED_STEP_SECONDS, Hierarchy, Scene};
use rmcp::{ErrorData, schemars};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Controls, MAX_TICKS, PlaySource, Session, Status};
use crate::{authoring::invalid, capture, io_error, review::save_report};

const FORMAT: u32 = 1;
const MAX_RUN_TICKS: u32 = 600;
const MAX_BASELINE_BYTES: u64 = 2 * 1024 * 1024;
static BENCHMARK: Mutex<()> = Mutex::new(());

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    /// Workspace-relative saved playable scene.
    pub path: String,
    /// Standard play steps, totaling 1 to 600 ticks per run.
    steps: Vec<Controls>,
    #[serde(default)]
    seed: u32,
    /// Repetitions, from 1 to 5. Defaults to 3.
    runs: Option<u32>,
    /// Optional offscreen render width and height, each from 1 to 2048 pixels.
    render_size: Option<[u32; 2]>,
    /// Millisecond budget per sample. Defaults to 16.67 ms (60 Hz).
    budget_ms: Option<f64>,
    /// Minimum relative p95 increase to flag, from 0 to 1000 percent. Defaults to 15.
    regression_percent: Option<f64>,
    /// Existing workspace-relative benchmark report JSON.
    pub baseline_path: Option<String>,
    /// New workspace-relative JSON report. Existing files are preserved.
    pub output_path: Option<String>,
}

pub(crate) fn run(
    path: &Path,
    baseline_path: Option<&Path>,
    output: Option<&Path>,
    input: Request,
) -> Result<Value, ErrorData> {
    let (runs, budget, tolerance) = (
        input.runs.unwrap_or(3),
        input.budget_ms.unwrap_or(1000.0 / 60.0),
        input.regression_percent.unwrap_or(15.0),
    );
    if !(1..=5).contains(&runs)
        || !(0.01..=1000.0).contains(&budget)
        || !(0.0..=1000.0).contains(&tolerance)
    {
        return Err(invalid(
            "Choose 1 to 5 runs, a 0.01 to 1000 ms budget and a 0 to 1000 percent regression threshold",
        ));
    }
    if input.steps.is_empty() || input.steps.len() > MAX_RUN_TICKS as usize {
        return Err(invalid(
            "Provide play steps totaling 1 to 600 ticks per run",
        ));
    }
    let mut requested_ticks = 0;
    for step in &input.steps {
        requested_ticks += step.validate()?;
        if requested_ticks > MAX_RUN_TICKS {
            return Err(invalid(
                "Provide play steps totaling 1 to 600 ticks per run",
            ));
        }
    }
    if input
        .render_size
        .is_some_and(|size| size.iter().any(|side| !(1..=2048).contains(side)))
    {
        return Err(invalid(
            "Render dimensions must be between 1 and 2048 pixels",
        ));
    }
    if output.is_some_and(|file| file.symlink_metadata().is_ok()) {
        return Err(invalid("Choose a new JSON report path"));
    }
    let baseline = baseline_path.map(load_baseline).transpose()?;
    let _benchmark = BENCHMARK
        .try_lock()
        .map_err(|_| io_error("Another benchmark is in progress"))?;
    let _offscreen = input
        .render_size
        .map(|_| capture::OFFSCREEN.try_lock())
        .transpose()
        .map_err(|_| io_error("Another offscreen render is in progress"))?;

    let source = PlaySource::load(path)?;
    let mut graphics = input
        .render_size
        .map(|size| Graphics::new(path, &source.scene, size))
        .transpose()?;
    let profile = json!({
        "scene_uuid":source.scene.scene_uuid, "seed":input.seed, "steps":input.steps, "runs":runs,
        "render_size":input.render_size, "adapter":graphics.as_ref().map(|graphics| &graphics.adapter),
        "os":std::env::consts::OS, "arch":std::env::consts::ARCH,
    });
    if baseline
        .as_ref()
        .is_some_and(|report| report["format"] != FORMAT || report["profile"] != profile)
    {
        return Err(invalid(
            "Use a baseline with the same scene UUID, inputs, seed, runs, render size and platform/adapter",
        ));
    }

    let scope = graphics.as_ref().map(|graphics| {
        graphics
            .device
            .push_error_scope(wgpu::ErrorFilter::Validation)
    });
    let capacity = (runs * requested_ticks) as usize;
    let (mut simulation, mut render, mut frame) =
        (Vec::with_capacity(capacity), Vec::new(), Vec::new());
    let mut outcomes = Vec::new();
    for _ in 0..runs {
        let mut session =
            Session::from_source(source.clone(), input.path.clone(), MAX_TICKS, input.seed)?;
        if let Some(graphics) = &mut graphics {
            graphics.draw(&mut session)?;
        }
        for step in &input.steps {
            if session.status() != Status::Running {
                break;
            }
            session.step_using(
                step.clone(),
                |session| {
                    let start = Instant::now();
                    session.runtime.tick(FIXED_STEP_SECONDS);
                    let simulation_ms = milliseconds(start.elapsed());
                    simulation.push(simulation_ms);
                    if let Some(graphics) = &mut graphics {
                        let render_start = Instant::now();
                        graphics.draw(session)?;
                        let render_ms = milliseconds(render_start.elapsed());
                        render.push(render_ms);
                        frame.push(simulation_ms + render_ms);
                    }
                    Ok(())
                },
                |_| {},
            )?;
        }
        let mark = session
            .replay
            .marks
            .last()
            .expect("session records tick zero");
        outcomes
            .push(json!({"ticks":session.tick, "status":session.status(), "digest":mark.digest}));
    }
    if let Some(scope) = scope
        && let Some(error) = pollster::block_on(scope.pop())
    {
        return Err(io_error(error));
    }
    if simulation.is_empty() {
        return Err(invalid("The scene ended before the first benchmark tick"));
    }

    let mut metrics = json!({"simulation":summarize(&mut simulation, budget)});
    let budget_metric = if graphics.is_some() {
        metrics["render"] = summarize(&mut render, budget);
        metrics["frame"] = summarize(&mut frame, budget);
        "frame"
    } else {
        "simulation"
    };
    let mut report = json!({
        "format":FORMAT, "engine_version":env!("CARGO_PKG_VERSION"), "path":input.path, "output_path":input.output_path,
        "source_digest":source.digest, "profile":profile, "outcomes":outcomes, "metrics":metrics,
        "budget_ms":budget, "budget_metric":budget_metric,
        "within_budget":metrics[budget_metric]["p95_ms"].as_f64().expect("sample summary has a p95") <= budget,
    });
    if let Some(baseline) = baseline {
        report["comparison"] = compare(&baseline, &report, tolerance)?;
    }
    if let Some(output) = output {
        save_report(output, &report)?;
    }
    Ok(report)
}

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn summarize(samples: &mut [f64], budget: f64) -> Value {
    samples.sort_unstable_by(f64::total_cmp);
    let percentile = |percent: usize| samples[(samples.len() * percent).div_ceil(100) - 1];
    json!({
        "samples":samples.len(), "p50_ms":percentile(50), "p95_ms":percentile(95),
        "p99_ms":percentile(99), "max_ms":samples[samples.len() - 1],
        "over_budget":samples.iter().filter(|&&sample| sample > budget).count(),
    })
}

fn load_baseline(path: &Path) -> Result<Value, ErrorData> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io_error)?
        .take(MAX_BASELINE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > MAX_BASELINE_BYTES {
        return Err(invalid("Benchmark baseline exceeds 2 MiB"));
    }
    serde_json::from_slice(&bytes)
        .map_err(|error| invalid(format!("Invalid benchmark baseline: {error}")))
}

fn compare(baseline: &Value, report: &Value, tolerance: f64) -> Result<Value, ErrorData> {
    let mut result = json!({"threshold_percent":tolerance, "behavior_changed":baseline["outcomes"] != report["outcomes"]});
    let baseline_runs = baseline["outcomes"]
        .as_array()
        .ok_or_else(|| invalid("Benchmark baseline is missing run outcomes"))?;
    let current_runs = report["outcomes"]
        .as_array()
        .expect("benchmark includes run outcomes");
    if baseline_runs
        .iter()
        .map(|run| &run["ticks"])
        .ne(current_runs.iter().map(|run| &run["ticks"]))
    {
        result["comparable"] = json!(false);
        result["reason"] = json!("The play runs produced a different number of ticks");
        return Ok(result);
    }
    let mut metrics = json!({});
    let mut regressed = false;
    for (metric, floor) in [("simulation", 0.05), ("render", 0.25), ("frame", 0.25)] {
        let Some(current) = report["metrics"][metric]["p95_ms"].as_f64() else {
            continue;
        };
        let prior = baseline["metrics"][metric]["p95_ms"]
            .as_f64()
            .filter(|ms| *ms >= 0.0)
            .ok_or_else(|| invalid(format!("Benchmark baseline is missing {metric} p95")))?;
        let change = current - prior;
        let slower = change > (prior * tolerance / 100.0).max(floor);
        regressed |= slower;
        metrics[metric] = json!({"baseline_p95_ms":prior, "current_p95_ms":current, "change_ms":change, "regressed":slower});
    }
    result["comparable"] = json!(true);
    result["regressed"] = json!(regressed);
    result["metrics"] = metrics;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_latency_and_budget_counts_capture_hitches() {
        let mut samples = [2.0; 100];
        samples[..6].copy_from_slice(&[12.0, 12.0, 13.0, 25.0, 25.0, 50.0]);
        let summary = summarize(&mut samples, 16.67);
        assert_eq!(summary["p50_ms"], 2.0);
        assert_eq!(summary["p95_ms"], 12.0);
        assert_eq!(summary["p99_ms"], 25.0);
        assert_eq!(summary["max_ms"], 50.0);
        assert_eq!(summary["over_budget"], 3);
    }

    #[test]
    fn comparison_checks_tick_counts_and_distinguishes_changes_from_noise() {
        let report = |ticks, digest, simulation, render| {
            json!({
                "outcomes":[{"ticks":ticks, "digest":digest}],
                "metrics":{"simulation":{"p95_ms":simulation}, "render":{"p95_ms":render}},
            })
        };
        let baseline = report(100, "before", 0.10, 4.0);
        let noisy = compare(&baseline, &report(100, "before", 0.12, 4.5), 15.0).unwrap();
        assert_eq!(noisy["regressed"], false);
        assert_eq!(noisy["behavior_changed"], false);
        let current = compare(&baseline, &report(100, "after", 0.12, 5.0), 15.0).unwrap();
        assert_eq!(current["metrics"]["simulation"]["regressed"], false);
        assert_eq!(current["metrics"]["render"]["regressed"], true);
        assert_eq!(current["regressed"], true);
        assert_eq!(current["behavior_changed"], true);
        let shorter = compare(&baseline, &report(80, "after", 1.0, 6.0), 15.0).unwrap();
        assert_eq!(shorter["comparable"], false);
        assert_eq!(shorter["behavior_changed"], true);
    }
}

struct Graphics {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    targets: Targets,
    adapter: Value,
    aspect: f32,
    hierarchy: Hierarchy,
}

impl Graphics {
    fn new(path: &Path, scene: &Scene, size: [u32; 2]) -> Result<Self, ErrorData> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&Default::default())).map_err(|error| {
                io_error(format!(
                    "A graphics adapter is required for render benchmarks: {error}"
                ))
            })?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).map_err(io_error)?;
        let info = adapter.get_info();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut renderer = Renderer::new(&device, &queue);
        let mut referenced = HashSet::new();
        referenced.extend(scene.tilemaps.values().map(|map| map.texture));
        for object in scene.referenced_objects() {
            referenced.extend(object.asset_references().map(|(_, id)| id));
            if let Some(texture) = object
                .material
                .and_then(|id| scene.materials.get(&id)?.texture)
            {
                referenced.insert(texture);
            }
        }
        let assets = scene.assets.iter().filter(|asset| {
            matches!(asset.kind, AssetKind::Model | AssetKind::Texture)
                && referenced.contains(&asset.id)
        });
        capture::upload_assets(&mut renderer, &device, &queue, path, assets)?;
        let targets = Targets::new(&device, size);
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(io_error(error));
        }
        Ok(Self {
            device,
            queue,
            renderer,
            targets,
            adapter: json!({"name":info.name, "backend":format!("{:?}", info.backend), "driver":info.driver,
                "driver_info":info.driver_info, "vendor":info.vendor, "device":info.device}),
            aspect: size[0] as f32 / size[1] as f32,
            hierarchy: scene.hierarchy().map_err(io_error)?,
        })
    }

    fn draw(&mut self, session: &mut Session) -> Result<(), ErrorData> {
        let frame = draw_objects(
            &session.scene,
            &self.hierarchy,
            Some(&mut session.runtime),
            Camera::default(),
            Some(session.camera_index),
            &[],
            None,
        );
        self.renderer.draw(
            &self.device,
            &self.queue,
            &self.targets,
            frame.render_scene(self.aspect, session.scene.sky),
        );
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(Duration::from_secs(20)),
            })
            .map_err(io_error)?;
        Ok(())
    }
}
