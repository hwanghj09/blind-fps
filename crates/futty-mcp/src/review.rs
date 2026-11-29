use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use futty_runtime::project::Project;
use rmcp::{ErrorData, handler::server::wrapper::Parameters, model::CallToolResult, schemars};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    BuildProject, Futty, ProjectFile,
    authoring::invalid,
    capture::Capture,
    io_error,
    operations::{self, Operations},
    replay::PlayTest,
    report::{self, Context, Stage},
    templates::CreateGame,
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    /// Existing workspace-relative project manifest.
    path: String,
    /// Standard play_test input for a single registered scene. Provide this or playtests.
    playtest: Option<PlayTest>,
    /// One to sixteen named cases for registered scenes. Provide this or playtest.
    playtests: Option<Vec<Scenario>>,
    /// Optional Ghost, candidate Feel/Surgery, and local Chaos Lab checks before capture/build.
    operations: Option<Operations>,
    /// Optional scene_capture input for a scene registered in the project.
    capture: Option<Capture>,
    /// Optional Windows packaging destination.
    build: Option<Build>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scenario {
    /// Unique case name for the report.
    name: String,
    /// Standard play_test input for a scene registered in the project.
    playtest: PlayTest,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Build {
    /// New workspace-relative output directory.
    output_path: String,
    /// Workspace-relative Windows x64 Futty player. Defaults to the configured player or dist/futty-editor.exe.
    template_path: Option<String>,
    /// Optional Windows x64 futty-mcp executable for multiplayer packaging.
    server_template_path: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Produce {
    /// Built-in template ID from project_template_list.
    template: String,
    /// New workspace-relative project folder. Its parent must exist.
    output_path: String,
    /// Optional seed and room counts for the power_maze_2d template.
    maze: Option<crate::templates::MazeOptions>,
    /// Optional new workspace-relative replay .json written by the template playtest.
    replay_path: Option<String>,
    /// Optional new workspace-relative PNG of the generated scene from its main camera.
    capture_path: Option<String>,
    /// Optional Windows packaging destination.
    build: Option<Build>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publish {
    /// New workspace-relative JSON report. Its parent must exist.
    output_path: String,
    workflow: Workflow,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "tool",
    content = "input",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Workflow {
    GameReview(Review),
    GameProduce(Produce),
}

#[derive(Serialize)]
struct Step {
    stage: Stage,
    passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    scenario: Option<String>,
}

pub(crate) fn run(server: &Futty, input: Review) -> Result<CallToolResult, ErrorData> {
    if input.operations.as_ref().is_some_and(Operations::is_empty) {
        return Err(invalid("Select at least one operations check"));
    }
    match (&input.playtest, &input.playtests) {
        (Some(_), None) => {}
        (None, Some(suite)) if (1..=16).contains(&suite.len()) => {
            let mut names = HashSet::new();
            for scenario in suite {
                let name = scenario.name.trim();
                if name.is_empty() || !names.insert(name) {
                    return Err(invalid(
                        "Provide a unique, non-empty name for each scenario",
                    ));
                }
            }
        }
        (None, None) if input.operations.is_some() => {}
        _ => {
            return Err(invalid(
                "Provide playtest, a list of 1 to 16 named playtests, or operations",
            ));
        }
    }
    let _lock = server.lock_edits().map_err(|error| {
        report::execution(
            io_error(error),
            Stage::ProjectValidation,
            Context::new(&input.path),
        )
    })?;
    let mut summary = json!({"schema_version":1,"path":input.path});
    let mut steps = Vec::new();
    let result = run_steps(server, input, &mut steps, &mut summary, None);
    Ok(finish(summary, steps, result))
}

pub(crate) fn produce(server: &Futty, input: Produce) -> Result<CallToolResult, ErrorData> {
    let relay = input.template == crate::signal_relay::ID;
    if relay
        && input
            .build
            .as_ref()
            .is_some_and(|build| build.server_template_path.is_none())
    {
        return Err(invalid(
            "Signal Relay packaging requires build.server_template_path for Server.exe",
        ));
    }
    let context = || Context::new(&input.output_path);
    let _lock = server
        .lock_edits()
        .map_err(|error| report::execution(io_error(error), Stage::ProjectCreation, context()))?;
    let mut steps = Vec::new();
    let mut summary = json!({
        "schema_version":1, "template":input.template, "output_path":input.output_path,
    });
    let result = (|| -> Result<(), Value> {
        let created = server.create_template_project(CreateGame {
            template: input.template,
            output_path: input.output_path.clone(),
            maze: input.maze,
        });
        steps.push(Step {
            stage: Stage::ProjectCreation,
            passed: created.is_ok(),
            scenario: None,
        });
        let created =
            created.map_err(|error| execution_failure(error, Stage::ProjectCreation, context()))?;
        summary["project_path"] = json!(created.project_path);
        summary["scene_path"] = json!(created.scene_path);
        let network_scene = relay.then(|| created.scene_path.clone());
        if let Some(manifest) = created.asset_manifest {
            summary["asset_manifest"] = json!(manifest);
            summary["quality"] = json!("procedural_prototype");
        }
        if let Some(maze) = created.maze {
            summary["maze"] = json!(maze);
        }

        let mut playtest: PlayTest = serde_json::from_value(created.playtest).map_err(|error| {
            steps.push(Step {
                stage: Stage::Playtest,
                passed: false,
                scenario: None,
            });
            execution_failure(
                io_error(error),
                Stage::Playtest,
                Context::new(&created.scene_path),
            )
        })?;
        playtest.replay_path = input.replay_path;
        let capture = input.capture_path.map(|output_path| Capture {
            path: created.scene_path,
            output_path,
            camera_id: None,
            width: None,
            height: None,
        });
        let review = Review {
            path: created.project_path,
            playtest: Some(playtest),
            playtests: None,
            operations: None,
            capture,
            build: input.build,
        };
        run_steps(
            server,
            review,
            &mut steps,
            &mut summary,
            network_scene.as_deref(),
        )
    })();
    Ok(finish(summary, steps, result))
}

fn run_steps(
    server: &Futty,
    input: Review,
    steps: &mut Vec<Step>,
    summary: &mut Value,
    network_scene: Option<&str>,
) -> Result<(), Value> {
    let Review {
        path,
        playtest,
        playtests,
        operations,
        capture,
        build,
    } = input;
    record(
        steps,
        Stage::ProjectValidation,
        None,
        Context::new(&path),
        server.project_validate(Parameters(ProjectFile { path: path.clone() })),
    )?;
    let project = server
        .project_path(&path, true)
        .and_then(|file| Project::load(&file).map_err(io_error));
    if let Some(playtest) = playtest {
        summary["playtest"] = review_playtest(server, &project, steps, None, playtest)?;
    } else if let Some(suite) = playtests {
        let mut results = Vec::with_capacity(suite.len());
        let mut first_failure = None;
        for Scenario { name, playtest } in suite {
            let scene = playtest.path.clone();
            let result = review_playtest(server, &project, steps, Some(&name), playtest);
            results.push(match result {
                Ok(result) => json!({
                    "name":name, "path":scene, "passed":true, "playtest":result,
                }),
                Err(report) => {
                    first_failure.get_or_insert_with(|| (name.clone(), report.clone()));
                    json!({"name":name, "path":scene, "passed":false, "failure_report":report})
                }
            });
        }
        summary["playtests"] = json!(results);
        if let Some((name, report)) = first_failure {
            summary["failed_scenario"] = json!(name);
            return Err(report);
        }
    }
    if let Some(operations) = operations {
        let project = project.as_ref().map_err(|error| {
            execution_failure(error.clone(), Stage::ProjectValidation, Context::new(&path))
        })?;
        let checks = operations::run(server, project, operations);
        let mut first_failure = None;
        let results: Vec<_> = checks
            .into_iter()
            .map(|(stage, result)| {
                if let Some(failure) = result.get("failure_report") {
                    first_failure.get_or_insert_with(|| failure.clone());
                }
                steps.push(Step {
                    stage,
                    passed: result["passed"] == true,
                    scenario: None,
                });
                result
            })
            .collect();
        summary["operations"] = json!(results);
        if let Some(failure) = first_failure {
            return Err(failure);
        }
    }
    if let Some(scene) = network_scene {
        let result = server.scene_path(scene, true).and_then(|file| {
            crate::signal_relay::verify_network(&file)
                .map(CallToolResult::structured)
                .map_err(io_error)
        });
        summary["network_playtest"] = record(
            steps,
            Stage::NetworkPlaytest,
            None,
            Context::new(scene),
            result,
        )?;
    }
    if let Some(capture) = capture {
        let context = Context::output(&capture.path, &capture.output_path);
        let image = project
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|project| require_scene(server, project, &capture.path))
            .and_then(|_| server.capture_scene(capture));
        summary["capture"] = record(steps, Stage::CameraCapture, None, context, image)?;
    }
    if let Some(build) = build {
        let context = Context::output(&path, &build.output_path);
        // The review holds the same edit lock used by the standalone build tool.
        let package = server.package_project(BuildProject {
            path: path.clone(),
            output_path: build.output_path,
            template_path: build.template_path,
            server_template_path: build.server_template_path,
        });
        summary["build"] = record(steps, Stage::WindowsBuild, None, context, package)?;
    }
    Ok(())
}

fn review_playtest(
    server: &Futty,
    project: &Result<Project, ErrorData>,
    steps: &mut Vec<Step>,
    scenario: Option<&str>,
    playtest: PlayTest,
) -> Result<Value, Value> {
    let mut context = Context::new(&playtest.path);
    context.seed = Some(playtest.seed);
    let played = project
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|project| require_scene(server, project, &playtest.path))
        .and_then(|_| server.play_test(Parameters(playtest)));
    let played = record(steps, Stage::Playtest, scenario, context, played)?;
    Ok(json!({
        "status":played["status"],"tick":played["tick"],"replay_path":played["replay_path"],
    }))
}

fn finish(mut summary: Value, steps: Vec<Step>, result: Result<(), Value>) -> CallToolResult {
    summary["passed"] = json!(result.is_ok());
    summary["steps"] = json!(steps);
    if let Err(report) = result {
        summary["failure_report"] = report;
    }
    CallToolResult::structured(summary)
}

pub(crate) fn publish(server: &Futty, input: Publish) -> Result<CallToolResult, ErrorData> {
    let Publish {
        output_path,
        workflow,
    } = input;
    let (source, artifacts): (&str, Vec<&str>) = match &workflow {
        Workflow::GameReview(review) => {
            let mut artifacts: Vec<_> = review
                .playtest
                .iter()
                .chain(review.playtests.iter().flatten().map(|case| &case.playtest))
                .filter_map(|case| case.replay_path.as_deref())
                .collect();
            artifacts.extend(
                review
                    .capture
                    .iter()
                    .map(|capture| capture.output_path.as_str()),
            );
            artifacts.extend(review.build.iter().map(|build| build.output_path.as_str()));
            artifacts.extend(
                review
                    .operations
                    .iter()
                    .filter_map(Operations::ghost_output),
            );
            (&review.path, artifacts)
        }
        Workflow::GameProduce(produce) => (
            &produce.output_path,
            [
                Some(produce.output_path.as_str()),
                produce.replay_path.as_deref(),
                produce.capture_path.as_deref(),
                produce
                    .build
                    .as_ref()
                    .map(|build| build.output_path.as_str()),
            ]
            .into_iter()
            .flatten()
            .collect(),
        ),
    };
    let source = source.to_owned();
    let report_error = |error| {
        report::execution(
            error,
            Stage::ReportPublish,
            Context::output(&source, &output_path),
        )
    };
    let output = server
        .workspace_file(&output_path, "json", false)
        .map_err(report_error)?;
    match output.symlink_metadata() {
        Ok(_) => return Err(report_error(invalid("Choose a new report path"))),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(report_error(io_error(error))),
    }
    for artifact in artifacts {
        // Outputs in a yet-to-be-created project cannot share this existing parent.
        if let Ok(artifact) = server.workspace_path(artifact, false)
            && (artifact == output
                || cfg!(windows)
                    && artifact
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&output.to_string_lossy()))
        {
            return Err(report_error(invalid(
                "Use a separate path for the report and workflow outputs",
            )));
        }
    }

    let (tool, result) = match workflow {
        Workflow::GameReview(review) => ("game_review", run(server, review)?),
        Workflow::GameProduce(produce) => ("game_produce", self::produce(server, produce)?),
    };
    let mut summary = result
        .structured_content
        .ok_or_else(|| report_error(io_error("Workflow returned no report")))?;
    summary["workflow"] = json!(tool);
    summary["engine_version"] = json!(env!("CARGO_PKG_VERSION"));
    summary["report_path"] = json!(output_path);
    if let Err(mut error) = save_report(&output, &summary) {
        error.data = Some(json!({"result":summary}));
        return Err(report_error(error));
    }
    Ok(CallToolResult::structured(summary))
}

pub(crate) fn save_report(path: &Path, report: &Value) -> Result<(), ErrorData> {
    let folder = path
        .parent()
        .ok_or_else(|| invalid("Report path requires a folder"))?;
    let mut temp = tempfile::NamedTempFile::new_in(folder).map_err(io_error)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), report).map_err(io_error)?;
    temp.as_file().sync_all().map_err(io_error)?;
    temp.persist_noclobber(path).map_err(io_error)?;
    Ok(())
}

pub(crate) fn require_scene(
    server: &Futty,
    project: &Project,
    path: &str,
) -> Result<PathBuf, ErrorData> {
    let scene = server.scene_path(path, true)?;
    if project
        .list()
        .scenes
        .keys()
        .any(|id| project.resolve(id).is_ok_and(|path| path == scene))
    {
        Ok(scene)
    } else {
        Err(invalid("Choose a scene registered in the reviewed project"))
    }
}

fn record(
    steps: &mut Vec<Step>,
    stage: Stage,
    scenario: Option<&str>,
    context: Context,
    result: Result<CallToolResult, ErrorData>,
) -> Result<Value, Value> {
    let payload = result.and_then(|result| {
        result
            .structured_content
            .ok_or_else(|| io_error("Review step returned no structured result"))
    });
    let result = match payload {
        Ok(payload) => match payload.get("failure_report") {
            Some(report) => Err(report.clone()),
            None => Ok(payload),
        },
        Err(error) => Err(execution_failure(error, stage, context)),
    };
    steps.push(Step {
        stage,
        passed: result.is_ok(),
        scenario: scenario.map(str::to_owned),
    });
    result
}

fn execution_failure(error: ErrorData, stage: Stage, context: Context) -> Value {
    report::execution(error, stage, context).data.unwrap()["failure_report"].clone()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use futty_runtime::Scene;

    use super::*;
    use crate::templates::{COIN_COLLECTION, COIN_RUNNER};

    fn write_windows_template(server: &Futty) -> [u8; 70] {
        let mut exe = [0_u8; 70];
        exe[..2].copy_from_slice(b"MZ");
        exe[60..64].copy_from_slice(&64_u32.to_le_bytes());
        exe[64..].copy_from_slice(b"PE\0\0\x64\x86");
        fs::write(server.root.join("Template.exe"), exe).unwrap();
        exe
    }

    #[test]
    fn signal_relay_produces_a_validated_cooperative_package() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        write_windows_template(&server);
        let result = produce(&server, serde_json::from_value(json!({
            "template":"signal_relay_3d", "output_path":"Relay", "replay_path":"Relay/win.json",
            "build":{"output_path":"Windows","template_path":"Template.exe","server_template_path":"Template.exe"},
        })).unwrap()).unwrap().structured_content.unwrap();
        assert_eq!(result["passed"], true, "{result:#}");
        assert_eq!(result["network_playtest"]["clients"], 2);
        assert_eq!(result["network_playtest"]["signal_clips_replicated"], 2);
        assert_eq!(result["network_playtest"]["animation_audio_cues"], 2);
        assert!(server.root.join("Relay/asset-manifest.json").is_file());
        assert!(server.root.join("Relay/win.json").is_file());
        assert!(server.root.join("Windows/Server.exe").is_file());
        let launch = futty_build::Launch::load(&server.root.join("Windows")).unwrap();
        let packaged =
            Scene::load(&launch.start_scene(&server.root.join("Windows")).unwrap()).unwrap();
        assert_eq!(
            packaged
                .assets
                .iter()
                .filter(|asset| asset.kind == crate::AssetKind::Wav)
                .count(),
            2
        );
    }

    #[test]
    fn operations_review_replays_ghost_and_blocks_packaging_on_a_candidate_regression() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        let created = server
            .game_create_from_template(Parameters(CreateGame {
                template: COIN_RUNNER.into(),
                output_path: "Runner".into(),
                maze: None,
            }))
            .unwrap()
            .structured_content
            .unwrap();
        write_windows_template(&server);
        let file = server.root.join(created["scene_path"].as_str().unwrap());
        let original = fs::read(&file).unwrap();
        let scene = Scene::load(&file).unwrap();
        let player = &scene.entities[scene.player_index().unwrap()];
        let coin = scene
            .entities
            .iter()
            .find(|object| object.name == "Coin 1")
            .unwrap();
        let mut request = json!({
            "path":created["project_path"],
            "operations":{
                "ghost":{
                    "batch":{"path":created["scene_path"],"output_path":"Ghost","seeds":[11]},
                    "min_successes":1,
                },
                "candidate":{
                    "playtest":created["playtest"],
                    "feel":{"path":created["scene_path"],"object_id":player.uuid,
                        "speed":player.character.unwrap().speed * 1.0001},
                    "surgery":{"path":created["scene_path"],"object_id":coin.uuid,"color":[0.2,0.5,0.9]},
                },
            },
            "build":{"output_path":"Passed","template_path":"Template.exe"},
        });
        let review = |request| {
            run(&server, serde_json::from_value(request).unwrap())
                .unwrap()
                .structured_content
                .unwrap()
        };
        let passed = review(request.clone());
        assert_eq!(passed["passed"], true, "{passed}");
        assert_eq!(passed["operations"][0]["verified_replays"], 3);
        assert_eq!(passed["operations"][1]["baseline"]["passed"], true);
        assert_eq!(passed["operations"][1]["candidate"]["passed"], true);
        assert_eq!(passed["operations"][1]["changed"], true);
        assert!(server.root.join("Passed/Game.exe").is_file());

        request["operations"]["ghost"]["batch"]["output_path"] = json!("Failed Ghost");
        request["operations"]["candidate"]["surgery"] = json!({
            "path":created["scene_path"], "object_id":player.uuid,
            "script":{"name":"Stop the run","source":"fn on_start(entity) { finish_game(\"failure\"); }"},
        });
        request["build"]["output_path"] = json!("Blocked");
        let failed = review(request);
        assert_eq!(failed["passed"], false, "{failed}");
        assert_eq!(failed["failure_report"]["stage"], "candidate_playtest");
        assert_eq!(failed["operations"][0]["passed"], true);
        assert_eq!(failed["operations"][1]["baseline"]["passed"], true);
        assert_eq!(failed["operations"][1]["candidate"]["status"], "failure");
        assert!(!server.root.join("Blocked").exists());
        assert_eq!(fs::read(file).unwrap(), original);
    }

    #[test]
    fn review_stops_on_failed_stages_and_only_packages_after_a_pass() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        let created = server
            .game_create_from_template(Parameters(CreateGame {
                template: COIN_RUNNER.into(),
                output_path: "Runner".into(),
                maze: None,
            }))
            .unwrap()
            .structured_content
            .unwrap();
        let project = &created["project_path"];
        let scene = &created["scene_path"];
        let recipe = &created["playtest"];
        let exe = write_windows_template(&server);
        let build = json!({"output_path":"Windows","template_path":"Template.exe"});
        let review = |request| {
            run(&server, serde_json::from_value(request).unwrap())
                .unwrap()
                .structured_content
                .unwrap()
        };

        let mut idle = recipe.clone();
        idle["steps"] = json!([{"ticks":10}]);
        let failed = review(json!({"path":project,"playtest":idle,
            "capture":{"path":scene,"output_path":"Preview.png"},"build":build}));
        assert_eq!(failed["passed"], false);
        assert_eq!(
            failed["steps"],
            json!([
                {"stage":"project_validation","passed":true},
                {"stage":"playtest","passed":false}
            ])
        );
        assert_eq!(failed["failure_report"]["code"], "unexpected_status");
        assert!(!server.root.join("Preview.png").exists());
        assert!(!server.root.join("Windows").exists());

        Scene::default()
            .save_new(&server.root.join("Unlisted.ron"))
            .unwrap();
        let mut foreign = recipe.clone();
        foreign["path"] = json!("Unlisted.ron");
        let rejected = review(json!({"path":project,"playtest":foreign}));
        assert_eq!(rejected["failure_report"]["stage"], "playtest");
        assert!(
            rejected["failure_report"]["message"]
                .as_str()
                .unwrap()
                .contains("registered")
        );

        let bad_capture = review(json!({"path":project,"playtest":recipe,
            "capture":{"path":scene,"output_path":"Preview.png","width":0},"build":build}));
        assert_eq!(bad_capture["failure_report"]["stage"], "camera_capture");
        assert_eq!(bad_capture["steps"].as_array().unwrap().len(), 3);
        assert!(!server.root.join("Windows").exists());

        let passed = review(json!({"path":project,"playtest":recipe,"build":build}));
        assert_eq!(passed["passed"], true, "{passed}");
        assert_eq!(passed["build"]["executable"], "Windows/Game.exe");
        assert_eq!(fs::read(server.root.join("Windows/Game.exe")).unwrap(), exe);
    }

    #[tokio::test]
    async fn publishes_production_and_failed_review_reports_as_new_files() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        write_windows_template(&server);
        let request = |path, replay| {
            json!({
                "output_path":path,
                "workflow":{"tool":"game_produce","input":{
                    "template":COIN_RUNNER,"output_path":"Runner","replay_path":replay,
                    "build":{"output_path":"Windows","template_path":"Template.exe"},
                }},
            })
        };
        let call = |input| Parameters(serde_json::from_value(input).unwrap());
        fs::write(server.root.join("Existing.json"), b"keep").unwrap();
        for input in [
            request("Existing.json", "Runner/Win.replay.json"),
            request("Replay.json", "Replay.json"),
        ] {
            let error = server.game_publish_report(call(input)).await.unwrap_err();
            assert_eq!(
                error.data.unwrap()["failure_report"]["stage"],
                "report_publish"
            );
            assert!(!server.root.join("Runner").exists());
        }
        assert_eq!(
            fs::read(server.root.join("Existing.json")).unwrap(),
            b"keep"
        );

        let produced = server
            .game_publish_report(call(request("Produced.json", "Runner/Win.replay.json")))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(produced["workflow"], "game_produce");
        assert_eq!(produced["passed"], true, "{produced}");
        assert_eq!(
            produced["playtest"]["replay_path"],
            "Runner/Win.replay.json"
        );
        assert_eq!(produced["build"]["executable"], "Windows/Game.exe");
        assert!(server.root.join("Windows/Game.exe").is_file());
        let load = |name| {
            serde_json::from_slice::<Value>(&fs::read(server.root.join(name)).unwrap()).unwrap()
        };
        assert_eq!(load("Produced.json"), produced);

        let failed = server
            .game_publish_report(call(json!({
                "output_path":"Failed.json",
                "workflow":{"tool":"game_review","input":{
                    "path":produced["project_path"],
                    "playtests":[{"name":"idle wins","playtest":{
                        "path":produced["scene_path"],"steps":[{"ticks":10}],"expect":"success",
                        "replay_path":"Runner/Idle.replay.json",
                    }}],
                    "build":{"output_path":"Failed-Windows","template_path":"Template.exe"},
                }},
            })))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(failed["workflow"], "game_review");
        assert_eq!(failed["passed"], false);
        assert_eq!(failed["failed_scenario"], "idle wins");
        assert_eq!(
            failed["playtests"][0]["failure_report"]["context"]["replay_path"],
            "Runner/Idle.replay.json"
        );
        assert_eq!(load("Failed.json"), failed);
        assert!(server.root.join("Runner/Idle.replay.json").is_file());
        assert!(!server.root.join("Failed-Windows").exists());
    }

    #[tokio::test]
    async fn named_review_collects_failures_and_gates_capture_and_packaging() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        let exe = write_windows_template(&server);
        let generate = |template: &str, output: &str| {
            server
                .game_create_from_template(Parameters(CreateGame {
                    template: template.into(),
                    output_path: output.into(),
                    maze: None,
                }))
                .unwrap()
                .structured_content
                .unwrap()
        };
        let runner = generate(COIN_RUNNER, "Runner");
        let coins = generate(COIN_COLLECTION, "Coins");
        let project = "Regression.futty.project.ron";
        server
            .project_create(Parameters(
                serde_json::from_value(json!({
                    "path":project,"start":"runner","scenes":{
                        "runner":runner["scene_path"],"coins":coins["scene_path"],
                    }
                }))
                .unwrap(),
            ))
            .unwrap();
        let idle = json!({
            "path":runner["scene_path"],"max_ticks":10,"steps":[{"ticks":10}],
            "expect":"tick_limit","expect_hud":{"coins":0},
        });
        let mut failed_route = idle.clone();
        failed_route["expect"] = json!("success");
        let mut coin_route = coins["playtest"].clone();
        coin_route["replay_path"] = json!("Coins/Win.replay.json");
        let request = |runner_case: &Value, coin_case: &Value, capture: Value| {
            json!({
                "path":project,
                "playtests":[
                    {"name":"idle cannot win","playtest":idle},
                    {"name":"runner wins","playtest":runner_case},
                    {"name":"coins win","playtest":coin_case},
                ],
                "capture":capture,
                "build":{"output_path":"Windows","template_path":"Template.exe"},
            })
        };
        let call = |input| Parameters(serde_json::from_value(input).unwrap());
        let failed = server
            .game_review(call(request(
                &failed_route,
                &coin_route,
                json!({"path":runner["scene_path"],"output_path":"Preview.png"}),
            )))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(failed["passed"], false);
        assert_eq!(failed["failed_scenario"], "runner wins");
        assert_eq!(
            failed["steps"],
            json!([
                {"stage":"project_validation","passed":true},
                {"stage":"playtest","scenario":"idle cannot win","passed":true},
                {"stage":"playtest","scenario":"runner wins","passed":false},
                {"stage":"playtest","scenario":"coins win","passed":true},
            ])
        );
        assert_eq!(failed["playtests"][0]["playtest"]["status"], "tick_limit");
        assert_eq!(
            failed["playtests"][1]["failure_report"]["code"],
            "unexpected_status"
        );
        assert_eq!(
            failed["playtests"][2]["playtest"]["replay_path"],
            "Coins/Win.replay.json"
        );
        assert!(server.root.join("Coins/Win.replay.json").is_file());
        assert!(!server.root.join("Preview.png").exists());
        assert!(!server.root.join("Windows").exists());

        let passed = server
            .game_review(call(request(
                &runner["playtest"],
                &coins["playtest"],
                Value::Null,
            )))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(passed["passed"], true, "{passed}");
        assert_eq!(passed["playtests"][1]["playtest"]["status"], "success");
        assert_eq!(passed["playtests"][2]["playtest"]["status"], "success");
        assert_eq!(passed["build"]["executable"], "Windows/Game.exe");
        assert_eq!(fs::read(server.root.join("Windows/Game.exe")).unwrap(), exe);

        let mut invalid = request(&runner["playtest"], &coins["playtest"], Value::Null);
        invalid["playtests"][1]["name"] = json!("coins win");
        assert!(server.game_review(call(invalid)).await.is_err());
    }

    #[tokio::test]
    async fn produce_packages_the_playtested_project_and_replays_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        let exe = write_windows_template(&server);
        let request = json!({
            "template": COIN_RUNNER,
            "output_path": "Runner",
            "replay_path": "Runner/Win.json",
            "build": {"output_path":"Windows","template_path":"Template.exe"},
        });
        let call = |input| Parameters(serde_json::from_value(input).unwrap());
        let result = server
            .game_produce(call(request.clone()))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(result["passed"], true, "{result}");
        assert_eq!(
            result["steps"],
            json!([
                {"stage":"project_creation","passed":true},
                {"stage":"project_validation","passed":true},
                {"stage":"playtest","passed":true},
                {"stage":"windows_build","passed":true},
            ])
        );
        assert_eq!(result["playtest"]["status"], "success");
        assert_eq!(result["build"]["executable"], "Windows/Game.exe");
        assert_eq!(fs::read(server.root.join("Windows/Game.exe")).unwrap(), exe);
        let project = server.root.join(result["project_path"].as_str().unwrap());
        let original = fs::read(&project).unwrap();
        assert!(
            server
                .root
                .join(result["scene_path"].as_str().unwrap())
                .is_file()
        );
        let replay = server
            .play_replay(Parameters(crate::ReplayFile {
                path: result["playtest"]["replay_path"].as_str().unwrap().into(),
            }))
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(replay["matched"], true);

        let retry = server
            .game_produce(call(request))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(retry["passed"], false);
        assert_eq!(retry["failure_report"]["stage"], "project_creation");
        assert_eq!(
            retry["steps"],
            json!([{"stage":"project_creation","passed":false}])
        );
        assert_eq!(fs::read(&project).unwrap(), original);
    }

    #[test]
    fn produce_preserves_completed_artifacts_and_stops_before_packaging() {
        let dir = tempfile::tempdir().unwrap();
        let server = Futty::new(dir.path().canonicalize().unwrap());
        write_windows_template(&server);
        fs::write(server.root.join("Preview.png"), b"keep").unwrap();
        let input = serde_json::from_value(json!({
            "template":COIN_RUNNER,
            "output_path":"Runner",
            "replay_path":"Runner/Win.json",
            "capture_path":"Preview.png",
            "build":{"output_path":"Windows","template_path":"Template.exe"},
        }))
        .unwrap();
        let failed = produce(&server, input).unwrap().structured_content.unwrap();
        assert_eq!(failed["passed"], false);
        assert_eq!(failed["failure_report"]["stage"], "camera_capture");
        assert_eq!(failed["playtest"]["status"], "success");
        assert!(server.root.join("Runner/Win.json").is_file());
        assert!(
            server
                .root
                .join(failed["project_path"].as_str().unwrap())
                .is_file()
        );
        assert_eq!(fs::read(server.root.join("Preview.png")).unwrap(), b"keep");
        assert!(!server.root.join("Windows").exists());
    }
}
