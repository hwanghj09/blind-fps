use std::{error::Error, fs, path::Path};

use futty_runtime::{SCENE_FORMAT_VERSION, Scene, SceneIssue, project::Project};
use rmcp::{ErrorData, schemars};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{authoring::invalid, check_scene_assets, io_error};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    /// Existing workspace-relative .futty.project.ron manifest.
    pub path: String,
    /// New workspace-relative directory to publish the migrated project. Omit for preview.
    pub output_path: Option<String>,
}

pub(crate) fn run(
    path: &Path,
    output: Option<&Path>,
    request: &Request,
) -> Result<Value, ErrorData> {
    let project = Project::load(path).map_err(io_error)?;
    let stage = output
        .map(|path| {
            require_new_directory(path)?;
            let parent = path
                .parent()
                .ok_or_else(|| invalid("Missing output parent"))?;
            tempfile::Builder::new()
                .prefix(".futty-migration-")
                .tempdir_in(parent)
                .map_err(io_error)
        })
        .transpose()?;

    let mut valid = true;
    let scenes: Vec<_> = project
        .list()
        .scenes
        .iter()
        .map(|(id, relative)| {
            let staged = stage.as_ref().map(|dir| dir.path().join(relative));
            let mut result = json!({"scene_id":id, "path":relative});
            let issues = match project
                .resolve(id)
                .and_then(|source| migrate_scene(&source, staged.as_deref()))
            {
                Ok((version, assets, issues)) => {
                    result["source_version"] = json!(version);
                    result["needs_upgrade"] = json!(version != SCENE_FORMAT_VERSION);
                    result["asset_count"] = json!(assets);
                    issues
                }
                Err(error) => vec![match error.downcast_ref::<SceneIssue>() {
                    Some(issue) => json!(issue),
                    None => json!({"field":"scene", "message":error.to_string()}),
                }],
            };
            valid &= issues.is_empty();
            result["issues"] = json!(issues);
            result
        })
        .collect();
    let mut result = json!({
        "path":request.path, "output_path":request.output_path, "start":project.list().start,
        "target_scene_version":SCENE_FORMAT_VERSION, "valid":valid, "migrated":false, "scenes":scenes,
    });

    if valid && let Some((stage, output)) = stage.zip(output) {
        let filename = project
            .path()
            .file_name()
            .ok_or_else(|| invalid("Missing project filename"))?;
        Project::create_with_scenes(&stage.path().join(filename), project.list().clone())
            .map_err(io_error)?;
        require_new_directory(output)?;
        fs::rename(stage.path(), output).map_err(io_error)?;
        let folder = request
            .output_path
            .as_deref()
            .unwrap_or_default()
            .trim_end_matches(['/', '\\']);
        result["project_path"] = json!(format!("{folder}/{}", filename.to_string_lossy()));
        result["migrated"] = json!(true);
    }
    Ok(result)
}

fn require_new_directory(path: &Path) -> Result<(), ErrorData> {
    if path.try_exists().map_err(io_error)? || path.symlink_metadata().is_ok() {
        return Err(invalid(
            "Choose a new output folder. The destination already exists.",
        ));
    }
    Ok(())
}

fn migrate_scene(
    source: &Path,
    staged: Option<&Path>,
) -> Result<(u32, usize, Vec<Value>), Box<dyn Error>> {
    let (scene, version) = Scene::decode_with_version(&fs::read_to_string(source)?)?;
    if let Some(entry) = staged {
        fs::create_dir_all(entry.parent().ok_or("Missing scene output parent")?)?;
        scene.save_new(entry)?;
    }
    let issues = check_scene_assets(&scene, |asset| {
        let bytes = futty_assets::read_saved(source, asset)?;
        if let Some(entry) = staged {
            futty_assets::save(entry, asset, &bytes)?;
        }
        Ok(bytes)
    });
    Ok((version, scene.assets.len(), issues))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futty_core::{Asset, AssetKind};
    use futty_runtime::{SceneDimension, project::SceneList};
    use uuid::Uuid;

    const IMAGE: &[u8] = include_bytes!("../templates/coin-runner/tiles.png");

    #[test]
    fn previews_and_upgrades_a_copy_with_nested_scenes_and_authoring_assets() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Original");
        let nested = source.join("Scenes");
        fs::create_dir_all(&nested).unwrap();
        let mut old = Scene::default();
        let texture = Asset {
            id: Uuid::new_v4(),
            name: "Unused tile".into(),
            kind: AssetKind::Texture,
        };
        let script = Asset {
            id: Uuid::new_v4(),
            name: "Rules".into(),
            kind: AssetKind::Script,
        };
        old.assets.extend([texture.clone(), script.clone()]);
        old.entities[0].script = Some(script.id);
        old.script_sources
            .insert(script.id, "fn on_update(entity, dt) {}".into());
        old.create_prefab(old.entities[0].uuid).unwrap();
        let old_path = nested.join("Legacy.futty.scene.ron");
        old.save_new(&old_path).unwrap();
        let old_bytes = change_format(&old_path, 1);
        futty_assets::save(&old_path, &texture, IMAGE).unwrap();

        let current = Scene::new(SceneDimension::TwoD);
        current
            .save_new(&source.join("Current.futty.scene.ron"))
            .unwrap();
        let manifest = source.join("Mixed.futty.project.ron");
        let project = Project::create_with_scenes(
            &manifest,
            SceneList {
                start: "old".into(),
                scenes: [
                    ("old".into(), "Scenes/Legacy.futty.scene.ron".into()),
                    ("current".into(), "Current.futty.scene.ron".into()),
                ]
                .into(),
            },
        )
        .unwrap();
        let manifest_bytes = fs::read(&manifest).unwrap();
        let mut request = Request {
            path: "Original/Mixed.futty.project.ron".into(),
            output_path: None,
        };
        let preview = run(&manifest, None, &request).unwrap();
        assert_eq!(preview["valid"], true);
        assert_eq!(preview["migrated"], false);
        assert_eq!(preview["scenes"][0]["needs_upgrade"], false);
        assert_eq!(preview["scenes"][1]["source_version"], 1);
        assert_eq!(preview["scenes"][1]["needs_upgrade"], true);

        let output = temp.path().join("Migrated");
        request.output_path = Some("Migrated".into());
        let result = run(&manifest, Some(&output), &request).unwrap();
        assert_eq!(result["migrated"], true);
        assert_eq!(result["project_path"], "Migrated/Mixed.futty.project.ron");
        let migrated = Project::load(&output.join("Mixed.futty.project.ron")).unwrap();
        assert_eq!(migrated.list().start, project.list().start);
        assert_eq!(migrated.list().scenes, project.list().scenes);
        let copied = migrated.resolve("old").unwrap();
        let (scene, version) =
            Scene::decode_with_version(&fs::read_to_string(&copied).unwrap()).unwrap();
        assert_eq!(version, SCENE_FORMAT_VERSION);
        assert_eq!(scene, old);
        assert_eq!(
            Scene::load(&migrated.resolve("current").unwrap()).unwrap(),
            current
        );
        assert_eq!(futty_assets::read_saved(&copied, &texture).unwrap(), IMAGE);
        assert_eq!(fs::read_to_string(&old_path).unwrap(), old_bytes);
        assert_eq!(fs::read(&manifest).unwrap(), manifest_bytes);
        assert!(run(&manifest, Some(&output), &request).is_err());
    }

    #[test]
    fn leaves_no_output_when_scenes_or_assets_cannot_be_migrated() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Original");
        fs::create_dir(&source).unwrap();
        let mut scene = Scene::default();
        let missing = Asset {
            id: Uuid::new_v4(),
            name: "Missing".into(),
            kind: AssetKind::Texture,
        };
        scene.assets.push(missing.clone());
        let first = source.join("Missing.futty.scene.ron");
        let second = source.join("Future.futty.scene.ron");
        scene.save_new(&first).unwrap();
        Scene::default().save_new(&second).unwrap();
        let manifest = source.join("Broken.futty.project.ron");
        Project::create_with_scenes(
            &manifest,
            SceneList {
                start: "missing".into(),
                scenes: [
                    ("missing".into(), "Missing.futty.scene.ron".into()),
                    ("future".into(), "Future.futty.scene.ron".into()),
                ]
                .into(),
            },
        )
        .unwrap();
        let future_version = SCENE_FORMAT_VERSION + 1;
        change_format(&second, future_version);
        let output = temp.path().join("Blocked");
        let request = Request {
            path: "Original/Broken.futty.project.ron".into(),
            output_path: Some("Blocked".into()),
        };
        let report = run(&manifest, Some(&output), &request).unwrap();
        assert_eq!(report["valid"], false);
        assert_eq!(report["migrated"], false);
        assert_eq!(
            report["scenes"][0]["issues"][0]["message"],
            format!("Unsupported scene version {future_version}")
        );
        assert_eq!(
            report["scenes"][1]["issues"][0]["asset_id"],
            json!(missing.id)
        );
        assert!(!output.exists());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    fn change_format(path: &Path, version: u32) -> String {
        let original = fs::read_to_string(path).unwrap();
        let changed = original.replace(
            &format!("format_version: {SCENE_FORMAT_VERSION},"),
            &format!("format_version: {version},"),
        );
        assert_ne!(changed, original);
        fs::write(path, &changed).unwrap();
        changed
    }
}
