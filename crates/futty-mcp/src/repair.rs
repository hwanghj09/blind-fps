use rmcp::{ErrorData, model::CallToolResult, schemars};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Futty, asset_issues,
    authoring::{self, Batch, invalid},
    diff, io_error,
    replay::PlayTest,
    report::{self, Context, Stage},
};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Repair {
    /// Standard scene_apply batch. Include the preview's expected_revision when applying.
    patch: Batch,
    /// Standard play_test request for the same scene. Omit replay_path for candidate tests.
    playtest: PlayTest,
    /// Save the candidate only after it passes and the scene revision still matches.
    #[serde(default)]
    apply: bool,
}

pub(crate) fn run(server: &Futty, input: Repair) -> Result<CallToolResult, ErrorData> {
    let Repair {
        patch,
        playtest,
        apply,
    } = input;
    let relative = patch.path.clone();
    let apply_error = |error| report::execution(error, Stage::SceneApply, Context::new(&relative));
    let validation_error =
        |error| report::execution(error, Stage::SceneValidation, Context::new(&relative));
    let mut play_context = Context::new(&playtest.path);
    play_context.seed = Some(playtest.seed);
    if playtest.replay_path.is_some() {
        return Err(report::execution(
            invalid("Omit replay_path for candidate tests; run play_test on the saved scene"),
            Stage::Playtest,
            play_context,
        ));
    }
    if apply && patch.expected_revision.is_none() {
        return Err(apply_error(invalid(
            "Provide expected_revision from the repair preview",
        )));
    }

    let _lock = apply
        .then(|| server.lock_edits())
        .transpose()
        .map_err(io_error)
        .map_err(apply_error)?;
    let path = server
        .scene_path(&relative, true)
        .map_err(validation_error)?;
    let test_path = server
        .scene_path(&playtest.path, true)
        .map_err(|error| report::execution(error, Stage::Playtest, Context::new(&playtest.path)))?;
    if test_path != path {
        return Err(report::execution(
            invalid("Test the same scene as the repair patch"),
            Stage::Playtest,
            play_context,
        ));
    }
    let (before, revision) = patch.read(&path).map_err(|error| {
        if apply {
            apply_error(error)
        } else {
            validation_error(error)
        }
    })?;
    let mut summary = json!({
        "schema_version": 1, "path": relative, "revision": revision,
        "passed": false, "applied": false,
    });
    let (candidate, objects) = match patch.prepare(&before) {
        Ok(candidate) => candidate,
        Err(error) => {
            let issue = error
                .data
                .as_ref()
                .and_then(|data| data.get("issue"))
                .cloned()
                .unwrap_or_else(|| json!({"message":error.message}));
            return Ok(report::validation(
                summary,
                Stage::SceneValidation,
                &relative,
                vec![issue],
                vec![],
            ));
        }
    };
    summary["changed"] = json!(before != candidate);
    summary["changes"] = diff::changes(&before, &candidate);
    let issues = asset_issues(&candidate, &path);
    if !issues.is_empty() {
        return Ok(report::validation(
            summary,
            Stage::SceneValidation,
            &relative,
            issues,
            vec![],
        ));
    }

    let played = server
        .play
        .test_candidate(path.clone(), candidate.clone(), playtest)
        .and_then(|result| {
            result
                .structured_content
                .ok_or_else(|| io_error("Candidate playtest returned no result"))
        })
        .map_err(|error| report::execution(error, Stage::Playtest, play_context))?;
    summary["playtest"] = json!({
        "status":played["status"], "tick":played["tick"], "checks":played["checks"],
    });
    if played["passed"] != true {
        summary["failure_report"] = played.get("failure_report").cloned().unwrap_or_else(|| {
            report::failure(
                Stage::Playtest,
                report::Code::ExecutionFailed,
                "Candidate playtest did not report a pass",
                Context::new(&relative),
                None,
            )
        });
        return Ok(CallToolResult::structured(summary));
    }
    summary["passed"] = json!(true);
    if apply {
        let (_, current) = authoring::read_revision(&path).map_err(apply_error)?;
        if current != revision {
            return Err(apply_error(ErrorData::invalid_params(
                "Scene changed during the repair test",
                Some(json!({"expected_revision":revision,"current_revision":current})),
            )));
        }
        let token = server
            .save_undoable(path, before, candidate)
            .map_err(apply_error)?;
        if let Some(token) = token {
            summary["applied"] = json!(true);
            summary["undo_token"] = json!(token);
            summary["objects"] = json!(objects);
        }
    } else {
        summary["preview_objects"] = json!(objects);
    }
    Ok(CallToolResult::structured(summary))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use futty_runtime::Scene;
    use rmcp::handler::server::wrapper::Parameters;
    use serde_json::Value;

    use super::*;
    use crate::{
        authoring::Undo,
        templates::{COIN_RUNNER, CreateGame},
    };

    #[tokio::test]
    async fn repair_previews_rejects_failed_or_stale_edits_and_can_undo_a_fix() {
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
        let relative = created["scene_path"].as_str().unwrap();
        let path = server.root.join(relative);
        let recipe = &created["playtest"];
        let mut scene = Scene::load(&path).unwrap();
        let player = scene.player_index().unwrap();
        let actor = &mut scene.entities[player];
        let id = actor.uuid;
        let controller = actor.character.as_mut().unwrap();
        let original_speed = controller.speed;
        controller.speed = 0.1;
        scene.save(&path).unwrap();
        let bytes = fs::read(&path).unwrap();

        let observed = || {
            server
                .play_test(Parameters(serde_json::from_value(recipe.clone()).unwrap()))
                .unwrap()
                .structured_content
                .unwrap()
        };
        let request = |speed, apply, revision: &Value| {
            Parameters(
                serde_json::from_value(json!({
                    "patch":{
                        "path":relative, "expected_revision":revision,
                        "edits":[{"op":"tune_character", "object":id, "speed":speed}],
                    },
                    "playtest":recipe,
                    "apply":apply,
                }))
                .unwrap(),
            )
        };
        assert_eq!(observed()["passed"], false);
        let preview = server
            .game_repair(request(original_speed, false, &Value::Null))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(preview["passed"], true, "{preview}");
        assert_eq!(preview["changed"], true);
        assert_eq!(preview["applied"], false);
        assert_eq!(preview["playtest"]["status"], "success");
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let blocked = server
            .game_repair(request(0.2, true, &preview["revision"]))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(blocked["passed"], false);
        assert_eq!(blocked["applied"], false);
        assert_eq!(blocked["failure_report"]["stage"], "playtest");
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let invalid = server
            .game_repair(request(0.0, false, &Value::Null))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(invalid["failure_report"]["code"], "validation_failed");
        assert_eq!(invalid["failure_report"]["stage"], "scene_validation");
        assert_eq!(fs::read(&path).unwrap(), bytes);

        let missing = server
            .game_repair(request(original_speed, true, &Value::Null))
            .await
            .unwrap_err();
        assert_eq!(
            missing.data.unwrap()["failure_report"]["stage"],
            "scene_apply"
        );

        let mut edited = bytes;
        edited.push(b'\n');
        fs::write(&path, &edited).unwrap();
        let stale = server
            .game_repair(request(original_speed, true, &preview["revision"]))
            .await
            .unwrap_err();
        let failure = stale.data.unwrap();
        assert_eq!(failure["failure_report"]["stage"], "scene_apply");
        assert_ne!(failure["current_revision"], preview["revision"]);
        assert_eq!(fs::read(&path).unwrap(), edited);

        let preview = server
            .game_repair(request(original_speed, false, &Value::Null))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let fixed = server
            .game_repair(request(original_speed, true, &preview["revision"]))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(fixed["passed"], true, "{fixed}");
        assert_eq!(fixed["applied"], true);
        assert_eq!(observed()["passed"], true);
        server
            .scene_undo(Parameters(Undo {
                path: relative.into(),
                undo_token: fixed["undo_token"].as_str().unwrap().into(),
            }))
            .unwrap();
        assert_eq!(Scene::load(&path).unwrap(), scene);
        assert_eq!(observed()["passed"], false);
    }
}
