use std::path::Path;

use futty_runtime::project::Project;
use rmcp::{ErrorData, model::CallToolResult, schemars};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    FeelChange, Futty, SceneFile, asset_issues,
    authoring::{self, Batch, invalid},
    chaos_lab, diff, ghost, io_error,
    replay::{PlayTest, Replay},
    report::{self, Code, Context, Stage},
    review::require_scene,
    surgery,
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operations {
    ghost: Option<GhostCheck>,
    candidate: Option<Candidate>,
    /// Registered Co-op Coin Hunt scene for local network fault checks.
    chaos_lab: Option<SceneFile>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct GhostCheck {
    batch: ghost::Batch,
    /// Minimum successful runs. Defaults to zero. All recorded replays must match.
    #[serde(default)]
    min_successes: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Candidate {
    feel: Option<FeelChange>,
    surgery: Option<surgery::Change>,
    /// The same test must pass on both the saved scene and the unsaved candidate. Omit replay_path.
    playtest: PlayTest,
}

impl Operations {
    pub(crate) fn is_empty(&self) -> bool {
        self.ghost.is_none() && self.candidate.is_none() && self.chaos_lab.is_none()
    }

    pub(crate) fn ghost_output(&self) -> Option<&str> {
        self.ghost
            .as_ref()
            .map(|ghost| ghost.batch.output_path.as_str())
    }
}

pub(crate) fn run(server: &Futty, project: &Project, input: Operations) -> Vec<(Stage, Value)> {
    let mut results = Vec::new();
    if let Some(ghost) = input.ghost {
        let context = Context::output(&ghost.batch.path, &ghost.batch.output_path);
        results.push(check(Stage::GhostBatch, context, || {
            run_ghost(server, project, ghost)
        }));
    }
    if let Some(candidate) = input.candidate {
        let mut context = Context::new(&candidate.playtest.path);
        context.seed = Some(candidate.playtest.seed);
        results.push(check(Stage::CandidatePlaytest, context, || {
            run_candidate(server, project, candidate)
        }));
    }
    if let Some(chaos) = input.chaos_lab {
        results.push(check(Stage::ChaosLab, Context::new(&chaos.path), || {
            let path = require_scene(server, project, &chaos.path)?;
            chaos_lab::inspect(&path).map_err(io_error)
        }));
    }
    results
}

fn check(
    stage: Stage,
    context: Context,
    run: impl FnOnce() -> Result<Value, ErrorData>,
) -> (Stage, Value) {
    let mut result = match run() {
        Ok(mut result) => {
            if result["passed"] != true {
                let message = result["error"]
                    .as_str()
                    .unwrap_or("The operations check failed");
                result["failure_report"] =
                    report::failure(stage, Code::FailedChecks, message, context, None);
            }
            result
        }
        Err(error) => {
            let error = report::execution(error, stage, context);
            json!({"passed":false, "failure_report":error.data.and_then(|data| data.get("failure_report").cloned())})
        }
    };
    result["stage"] = json!(stage);
    (stage, result)
}

fn run_ghost(server: &Futty, project: &Project, input: GhostCheck) -> Result<Value, ErrorData> {
    let ticks = input.batch.validate()?;
    if input.min_successes > input.batch.personas.len() * input.batch.seeds.len() {
        return Err(invalid(
            "Ghost min_successes cannot exceed the number of runs",
        ));
    }
    let scene = require_scene(server, project, &input.batch.path)?;
    let output = server.workspace_path(&input.batch.output_path, false)?;
    let report = structured(
        server
            .play
            .ghost_batch(scene.clone(), input.batch, output, ticks)?,
    )?;
    let runs = report["runs"]
        .as_array()
        .ok_or_else(|| io_error("Ghost report returned no runs"))?;
    let mut successes = 0;
    let mut failed_replays = Vec::new();
    for run in runs {
        successes += usize::from(run["status"] == "success");
        let filename = run["replay_path"]
            .as_str()
            .ok_or_else(|| io_error("Ghost run returned no replay path"))?;
        let replay = (|| {
            let path = server.workspace_file(filename, "json", true)?;
            let replay = Replay::load(&path)?;
            structured(server.play.replay(scene.clone(), replay)?)
        })();
        match replay {
            Ok(replay) if replay["matched"] == true => {}
            Ok(replay) => failed_replays.push(json!({"path":filename,"result":replay})),
            Err(error) => failed_replays.push(json!({"path":filename,"error":error.message})),
        }
    }
    let error = if !failed_replays.is_empty() {
        Some("One or more Ghost replays diverged or could not run")
    } else if successes < input.min_successes {
        Some("Ghost successes were below min_successes")
    } else {
        None
    };
    Ok(json!({
        "passed":error.is_none(), "error":error, "scene":report["scene"], "report_path":report["report_path"],
        "runs":runs.len(), "verified_replays":runs.len() - failed_replays.len(), "failed_replays":failed_replays,
        "successes":successes, "min_successes":input.min_successes, "summary":report["summary"],
    }))
}

fn run_candidate(server: &Futty, project: &Project, input: Candidate) -> Result<Value, ErrorData> {
    if input.feel.is_none() && input.surgery.is_none() {
        return Err(invalid("Provide a Feel edit, a Surgery edit, or both"));
    }
    if input.playtest.replay_path.is_some() {
        return Err(invalid("Omit replay_path when testing a candidate"));
    }
    let path = require_scene(server, project, &input.playtest.path)?;
    let (before, revision) = authoring::read_revision(&path)?;
    let mut after = before.clone();
    let mut feel = None;
    let mut surgery = None;
    if let Some(edit) = input.feel {
        same_scene(server, &path, &edit.path)?;
        if edit
            .expected_revision
            .as_ref()
            .is_some_and(|expected| expected != &revision)
        {
            return Err(invalid("Scene changed since the requested Feel revision"));
        }
        let object_id = edit.object_id;
        let (candidate, _) = Batch::from(edit).prepare(&after)?;
        after = candidate;
        feel = Some(json!({"object_id":object_id}));
    }
    if let Some(edit) = input.surgery {
        same_scene(server, &path, &edit.path)?;
        let (candidate, details) = edit.prepare(&after)?;
        after = candidate;
        surgery = Some(details);
    }
    let issues = asset_issues(&after, &path);
    if !issues.is_empty() {
        return Ok(
            json!({"passed":false,"error":"Candidate assets failed validation","revision":revision,"issues":issues}),
        );
    }
    let changed = before != after;
    let changes = diff::changes(&before, &after);
    let baseline = structured(server.play.test_candidate(
        path.clone(),
        before,
        input.playtest.clone(),
    )?)?;
    let relative = input.playtest.path.clone();
    let candidate = structured(server.play.test_candidate(path, after, input.playtest)?)?;
    let error = if baseline["passed"] != true {
        Some("The baseline scene failed the playtest")
    } else if candidate["passed"] != true {
        Some("The Feel/Surgery candidate failed the playtest")
    } else {
        None
    };
    let evidence = |result: &Value| {
        json!({"passed":result["passed"], "status":result["status"], "tick":result["tick"],
            "checks":result["checks"], "failure_report":result["failure_report"]})
    };
    Ok(json!({
        "passed":error.is_none(), "error":error, "path":relative, "revision":revision,
        "changed":changed, "changes":changes, "feel":feel, "surgery":surgery,
        "baseline":evidence(&baseline), "candidate":evidence(&candidate),
    }))
}

fn same_scene(server: &Futty, path: &Path, edit_path: &str) -> Result<(), ErrorData> {
    if server.scene_path(edit_path, true)? != path {
        return Err(invalid("Use the candidate playtest's scene for both edits"));
    }
    Ok(())
}

fn structured(result: CallToolResult) -> Result<Value, ErrorData> {
    result
        .structured_content
        .ok_or_else(|| io_error("Operations check returned no structured result"))
}
