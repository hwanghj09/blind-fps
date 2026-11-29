use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
};

use futty_core::Asset;
use futty_runtime::{Object, Scene, project::Project};
use rmcp::{ErrorData, schemars};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{authoring::invalid, io_error};

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    /// Existing workspace-relative .futty.project.ron file.
    pub path: String,
    /// Restrict the graph to this registered scene ID.
    scene_id: Option<String>,
    /// Restrict the graph to this asset UUID within each selected scene.
    #[schemars(with = "Option<String>")]
    asset_id: Option<Uuid>,
}

pub(crate) fn inspect(root: &Path, path: &Path, query: &Query) -> Result<Value, ErrorData> {
    let project = Project::load(path).map_err(io_error)?;
    if let Some(id) = &query.scene_id
        && !project.list().scenes.contains_key(id)
    {
        return Err(invalid(format!("Unknown scene ID {id:?}")));
    }

    let mut complete = true;
    let scenes: Vec<_> = project
        .list()
        .scenes
        .iter()
        .filter(|(id, _)| {
            query
                .scene_id
                .as_ref()
                .is_none_or(|requested| requested == *id)
        })
        .map(|(id, relative)| {
            let mut entry = json!({"scene_id":id, "path":relative});
            match project.resolve(id).and_then(|path| {
                let scene = Scene::load(&path)?;
                Ok(scene_assets(root, &path, &scene, query.asset_id))
            }) {
                Ok(assets) => entry["assets"] = json!(assets),
                Err(error) => {
                    complete = false;
                    entry["issue"] = json!(error.to_string());
                }
            }
            entry
        })
        .collect();
    Ok(json!({"path":query.path, "asset_id":query.asset_id, "complete":complete, "scenes":scenes}))
}

fn scene_assets(root: &Path, path: &Path, scene: &Scene, filter: Option<Uuid>) -> Vec<Value> {
    let mut references: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for object in &scene.entities {
        object_references(scene, object, None, filter, &mut references);
    }
    for (id, prefab) in &scene.prefabs {
        for object in &prefab.entities {
            object_references(
                scene,
                object,
                Some((*id, &prefab.name)),
                filter,
                &mut references,
            );
        }
    }
    for (id, material) in &scene.materials {
        if let Some(texture) = material.texture.filter(|id| selected(filter, *id)) {
            references
                .entry(texture)
                .or_default()
                .push(json!({"owner":"material", "id":id, "name":material.name, "slot":"texture"}));
        }
    }
    for widget in &scene.hud {
        if let Some(image) = widget.image.filter(|id| selected(filter, *id)) {
            references
                .entry(image)
                .or_default()
                .push(json!({"owner":"hud", "id":widget.id, "name":widget.label, "slot":"image"}));
        }
    }
    for (id, map) in &scene.tilemaps {
        if selected(filter, map.texture) {
            references.entry(map.texture).or_default().push(json!({
                "owner":"tilemap", "id":id, "name":map.name, "slot":"texture",
            }));
        }
    }

    let packaged: HashSet<_> = futty_build::packaged_assets(scene)
        .map(|asset| asset.id)
        .collect();
    scene
        .assets
        .iter()
        .filter(|asset| selected(filter, asset.id))
        .map(|asset| {
            let storage = if scene.script_sources.contains_key(&asset.id) {
                json!({"status":"embedded"})
            } else {
                file_storage(root, path, asset)
            };
            json!({"id":asset.id, "name":asset.name, "kind":asset.kind,
                "storage":storage, "packaged":packaged.contains(&asset.id),
                "references":references.remove(&asset.id).unwrap_or_default()})
        })
        .collect()
}

fn selected(filter: Option<Uuid>, id: Uuid) -> bool {
    filter.is_none_or(|requested| requested == id)
}

fn object_references(
    scene: &Scene,
    object: &Object,
    prefab: Option<(Uuid, &str)>,
    filter: Option<Uuid>,
    references: &mut HashMap<Uuid, Vec<Value>>,
) {
    let material = object
        .material
        .and_then(|id| Some((scene.materials.get(&id)?.texture?, id)));
    let slots = object
        .asset_references()
        .map(|(slot, id)| (slot, id, None))
        .chain(material.map(|(texture, id)| ("material.texture", texture, Some(id))));
    for (slot, id, material_id) in slots.filter(|(_, id, _)| selected(filter, *id)) {
        let owner = if prefab.is_some() {
            "prefab_object"
        } else {
            "object"
        };
        let mut reference =
            json!({"owner":owner, "id":object.uuid, "name":object.name, "slot":slot});
        if let Some((id, name)) = prefab {
            reference["prefab"] = json!({"id":id, "name":name});
        }
        if let Some(id) = material_id {
            reference["material_id"] = json!(id);
        }
        references.entry(id).or_default().push(reference);
    }
}

fn file_storage(root: &Path, scene: &Path, asset: &Asset) -> Value {
    let path = futty_assets::saved_path(scene, asset);
    let relative = path
        .strip_prefix(root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/");
    match futty_assets::resolve_saved(scene, asset) {
        Ok(_) => json!({"status":"present", "path":relative}),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            json!({"status":"missing", "path":relative})
        }
        Err(error) => json!({"status":"unavailable", "path":relative, "issue":error.to_string()}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futty_core::AssetKind;
    use futty_runtime::{HudKind, HudWidget, Material, Prefab, Sprite, project::SceneList};
    use glam::{Vec2, Vec3};
    use std::fs;

    #[test]
    fn reports_scene_scoped_references_storage_and_package_reachability() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let main = root.join("Main.futty.scene.ron");
        let nested = root.join("Nested/Second.futty.scene.ron");
        fs::create_dir(root.join("Nested")).unwrap();
        let asset = |name: &str, kind| Asset {
            id: Uuid::new_v4(),
            name: name.into(),
            kind,
        };
        let shared = asset("Shared", AssetKind::Texture);
        let dormant = asset("Prefab Only", AssetKind::Texture);
        let script = asset("Spawner", AssetKind::Script);
        let material = Uuid::new_v4();
        let mut scene = Scene::default();
        scene.assets = vec![shared.clone(), dormant.clone(), script.clone()];
        scene
            .script_sources
            .insert(script.id, "fn on_start() {}".into());
        scene.materials.insert(
            material,
            Material {
                texture: Some(shared.id),
                ..Default::default()
            },
        );
        let mut cube = Object::cube("Target".into(), Vec3::ZERO);
        cube.texture = Some(shared.id);
        cube.material = Some(material);
        scene.entities.push(cube);
        let mut widget = HudWidget::new(HudKind::Image);
        widget.image = Some(shared.id);
        scene.hud.push(widget);
        let mut node = Object::cube("Sprite".into(), Vec3::ZERO);
        node.sprite = Some(Sprite {
            texture: dormant.id,
            size: Vec2::ONE,
            billboard: Default::default(),
            sheet: None,
            planar: None,
        });
        let prefab_id = Uuid::new_v4();
        scene.prefabs.insert(
            prefab_id,
            Prefab {
                name: "Effects".into(),
                entities: vec![node],
                source: None,
            },
        );
        scene.save(&main).unwrap();
        futty_assets::save(
            &main,
            &shared,
            include_bytes!("../templates/coin-runner/tiles.png"),
        )
        .unwrap();
        let mut second = Scene::default();
        second.assets.push(shared.clone());
        second.save(&nested).unwrap();

        let project = root.join("Assets.futty.project.ron");
        Project::create_with_scenes(
            &project,
            SceneList {
                start: "main".into(),
                scenes: [
                    ("main".into(), "Main.futty.scene.ron".into()),
                    ("second".into(), "Nested/Second.futty.scene.ron".into()),
                ]
                .into(),
            },
        )
        .unwrap();
        let mut query = Query {
            path: "Assets.futty.project.ron".into(),
            scene_id: None,
            asset_id: None,
        };
        let graph = inspect(&root, &project, &query).unwrap();
        assert_eq!(graph["complete"], true);
        let assets = graph["scenes"][0]["assets"].as_array().unwrap();
        assert_eq!(assets[0]["storage"]["status"], "present");
        assert_eq!(assets[0]["packaged"], true);
        let references = assets[0]["references"].as_array().unwrap();
        assert_eq!(references.len(), 4);
        assert_eq!(references[0]["slot"], "texture");
        assert_eq!(references[1]["material_id"], json!(material));
        assert_eq!(references[2]["owner"], "material");
        assert_eq!(references[3]["owner"], "hud");
        assert_eq!(assets[1]["storage"]["status"], "missing");
        assert_eq!(assets[1]["packaged"], false);
        assert_eq!(assets[1]["references"][0]["prefab"]["id"], json!(prefab_id));
        assert_eq!(assets[1]["references"][0]["slot"], "sprite.texture");
        assert_eq!(assets[2]["storage"]["status"], "embedded");
        assert_eq!(assets[2]["references"], json!([]));

        query.asset_id = Some(shared.id);
        let graph = inspect(&root, &project, &query).unwrap();
        let other = &graph["scenes"][1]["assets"][0];
        assert_eq!(other["id"], json!(shared.id));
        assert_eq!(other["storage"]["status"], "missing");
        assert_eq!(
            other["storage"]["path"],
            format!("Nested/Assets/Futty/{}.png", shared.id)
        );
        assert_eq!(other["references"], json!([]));
        assert_eq!(other["packaged"], false);

        scene.entities.last_mut().unwrap().script = Some(script.id);
        scene.save(&main).unwrap();
        fs::remove_file(&nested).unwrap();
        query.asset_id = Some(dormant.id);
        let graph = inspect(&root, &project, &query).unwrap();
        assert_eq!(graph["complete"], false);
        assert!(graph["scenes"][1]["issue"].is_string());
        assert_eq!(graph["scenes"][0]["assets"][0]["packaged"], true);
        query.scene_id = Some("main".into());
        let graph = inspect(&root, &project, &query).unwrap();
        assert_eq!(graph["complete"], true);
        assert_eq!(graph["scenes"].as_array().unwrap().len(), 1);
    }
}
