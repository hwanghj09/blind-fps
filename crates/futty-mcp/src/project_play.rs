use std::{collections::BTreeMap, path::Path};

use futty_runtime::{
    ScriptFields,
    project::{MAX_SCENES, Project},
};
use rmcp::{ErrorData, model::CallToolResult, schemars};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Controls, MAX_TICKS, PlaySource, Session, Status, values_match};
use crate::{
    authoring::invalid,
    io_error,
    report::{self, Code, Context, Evidence, Stage},
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectTest {
    /// Workspace-relative project manifest. Starts at the project's configured start scene.
    pub path: String,
    #[serde(default)]
    pub seed: u32,
    /// Total tick limit across the route, from 1 to 36000. Defaults to 3600.
    max_ticks: Option<u32>,
    /// Ordered expected scene IDs and the controls to apply in each scene.
    route: Vec<Segment>,
    /// Expected final status. Defaults to success.
    expect: Option<Status>,
    /// Expected HUD bindings in the final scene.
    #[serde(default)]
    expect_hud: BTreeMap<String, Value>,
    /// Expected values in the final shared game state.
    #[serde(default)]
    expect_game_state: BTreeMap<String, Value>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Segment {
    /// Registered scene ID.
    scene: String,
    /// Standard play steps. Unused ticks stop at a transition.
    steps: Vec<Controls>,
}

#[derive(Serialize)]
struct Visit {
    scene: String,
    ticks: u32,
    end_tick: u32,
    status: Status,
    requested_scene: Option<String>,
}

pub(super) fn run(path: &Path, input: ProjectTest) -> Result<CallToolResult, ErrorData> {
    let project = Project::load(path).map_err(io_error)?;
    let budget = input.max_ticks.unwrap_or(3600);
    if !(1..=MAX_TICKS).contains(&budget) {
        return Err(invalid("max_ticks must be between 1 and 36000"));
    }
    if !(1..=MAX_SCENES).contains(&input.route.len())
        || input
            .route
            .iter()
            .map(|segment| segment.steps.len())
            .sum::<usize>()
            > MAX_TICKS as usize
        || input
            .route
            .iter()
            .any(|segment| !project.list().scenes.contains_key(&segment.scene))
    {
        return Err(invalid(
            "Provide a route of 1 to 64 registered scenes and up to 36000 play steps",
        ));
    }
    for values in [&input.expect_hud, &input.expect_game_state] {
        if values.len() > 64
            || values
                .values()
                .any(|value| !value.is_number() && !value.is_boolean() && !value.is_string())
        {
            return Err(invalid(
                "Expected HUD and game state entries must be numbers, booleans or strings",
            ));
        }
    }
    for step in input.route.iter().flat_map(|segment| &segment.steps) {
        step.validate()?;
    }

    let expected_route: Vec<_> = input
        .route
        .iter()
        .map(|segment| segment.scene.clone())
        .collect();
    let mut route = input.route.into_iter().peekable();
    let mut visited = Vec::with_capacity(expected_route.len());
    let mut scene = project.list().start.clone();
    let mut game_state = ScriptFields::new();
    let mut tick = 0;
    let mut final_scene = loop {
        let entry = project.resolve(&scene).map_err(io_error)?;
        let source = PlaySource::load(&entry)
            .map_err(|error| io_error(format!("Scene {scene:?}: {}", error.message)))?;
        let mut session = Session::from_source_with_state(
            source,
            scene.clone(),
            budget - tick,
            input.seed,
            game_state,
        )
        .map_err(|error| io_error(format!("Scene {scene:?}: {}", error.message)))?;

        let segment = route.next().filter(|segment| segment.scene == scene);
        let matches_plan = segment.is_some();
        if let Some(segment) = segment {
            for step in segment.steps {
                if session.status() != Status::Running {
                    break;
                }
                session.step(step, |_| {})?;
            }
        }
        tick += session.tick;
        let status = session.status();
        visited.push(Visit {
            scene,
            ticks: session.tick,
            end_tick: tick,
            status,
            requested_scene: session.requested_scene.clone(),
        });
        if matches_plan
            && status == Status::SceneTransition
            && let Some(next) = &session.requested_scene
            && route.peek().is_some_and(|segment| &segment.scene == next)
        {
            scene = next.clone();
            game_state = session.runtime.game_state().clone();
        } else {
            break session;
        }
    };

    let status = final_scene.status();
    let expected = input.expect.unwrap_or(Status::Success);
    let last_observation = final_scene.observation()?;
    let actual_route: Vec<_> = visited.iter().map(|visit| &visit.scene).collect();
    let route_passed =
        status != Status::SceneTransition && actual_route.iter().copied().eq(expected_route.iter());
    let mut checks = vec![json!({
        "kind":"route", "expected":expected_route, "actual":actual_route,
        "requested_scene":final_scene.requested_scene, "passed":route_passed,
    })];
    for (kind, values) in [
        ("hud", input.expect_hud),
        ("game_state", input.expect_game_state),
    ] {
        for (key, expected) in values {
            let actual = &last_observation[kind][&key];
            checks.push(json!({
                "kind":kind, "key":key, "expected":expected, "actual":actual,
                "passed":values_match(actual, &expected),
            }));
        }
    }
    let passed = status == expected && checks.iter().all(|check| check["passed"] == true);
    let mut response = json!({
        "passed":passed, "path":input.path, "seed":input.seed, "expected":expected, "status":status, "tick":tick,
        "segments":visited, "checks":checks, "last_observation":last_observation,
    });
    if !passed {
        let (code, message) = if !route_passed {
            (
                Code::FailedChecks,
                "Project followed a different scene route",
            )
        } else if status != expected {
            (
                Code::UnexpectedStatus,
                "Project playtest ended with a different status",
            )
        } else {
            (
                Code::FailedChecks,
                "Project playtest expectations did not match",
            )
        };
        let mut context = Context::new(&input.path);
        context.seed = Some(input.seed);
        context.tick = Some(tick);
        let failed_checks = checks
            .into_iter()
            .filter(|check| check["passed"] == false)
            .collect();
        response["failure_report"] = report::failure(
            Stage::Playtest,
            code,
            message,
            context,
            Some(Evidence::Playtest {
                expected,
                actual: status,
                failed_checks,
            }),
        );
    }
    Ok(CallToolResult::structured(response))
}

#[cfg(test)]
mod tests {
    use rmcp::handler::server::wrapper::Parameters;

    use super::*;
    use crate::Futty;

    #[tokio::test]
    async fn follows_the_project_route_with_shared_state_and_one_tick_budget() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let server = Futty::new(workspace);
        let recipe: Value = serde_json::from_str(include_str!(
            "../../../examples/project-playtest/playtest.json"
        ))
        .unwrap();
        let input = |value| Parameters(serde_json::from_value(value).unwrap());
        let result = server
            .project_play_test(input(recipe.clone()))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(result["passed"], true, "{result}");
        assert_eq!(result["segments"][0]["scene"], "workshop");
        assert_eq!(result["segments"][0]["status"], "scene_transition");
        assert_eq!(result["segments"][0]["requested_scene"], "control");
        assert_eq!(result["segments"][1]["scene"], "control");
        assert_eq!(
            result["last_observation"]["game_state"],
            json!({"relay_power":true,"route_complete":true})
        );
        assert_eq!(
            result["last_observation"]["hud"]["relay_status"],
            "COMPLETE"
        );
        let first = result["segments"][0]["ticks"].as_u64().unwrap();
        let second = result["segments"][1]["ticks"].as_u64().unwrap();
        assert_eq!(result["tick"], first + second);
        let repeated = server
            .project_play_test(input(recipe.clone()))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(repeated, result);

        let mut timeout = recipe.clone();
        timeout["max_ticks"] = json!(first + 3);
        timeout["expect"] = json!("tick_limit");
        timeout["expect_hud"] = json!({"relay_status":"ONLINE"});
        timeout["expect_game_state"] = json!({"relay_power":true});
        let timed = server
            .project_play_test(input(timeout))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(timed["passed"], true, "{timed}");
        assert_eq!(timed["tick"], first + 3);
        assert_eq!(timed["segments"][1]["ticks"], 3);

        let mut wrong_route = recipe.clone();
        wrong_route["route"][1]["scene"] = json!("workshop");
        let failed = server
            .project_play_test(input(wrong_route))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(failed["passed"], false);
        assert_eq!(failed["failure_report"]["code"], "failed_checks");
        assert_eq!(failed["checks"][0]["actual"], json!(["workshop"]));
        assert_eq!(failed["checks"][0]["requested_scene"], "control");

        let standalone = server
            .play_test(Parameters(
                serde_json::from_value(json!({
                    "path":"examples/project-playtest/Control Room.futty.scene.ron",
                    "steps":recipe["route"][1]["steps"],"expect":"running",
                    "expect_hud":{"relay_status":"OFFLINE"},
                }))
                .unwrap(),
            ))
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(standalone["passed"], true, "{standalone}");
    }
}
