use std::{
    collections::HashSet,
    error::Error,
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use futty_audio::Audio;
use futty_core::{Asset, AssetKind, Camera};
use futty_runtime::{
    Scene,
    project::{Project, SceneList, is_project},
};
use serde::{Deserialize, Serialize};

pub const MANIFEST: &str = "game.futty.build.ron";
pub const SCENE: &str = "game.futty.scene.ron";
pub const SERVER: &str = "Server.exe";
pub const LINUX_SERVER: &str = "Server";
pub const FORMAT: u32 = 1;

#[derive(Serialize, Deserialize)]
pub struct Launch {
    pub format: u32,
    pub camera: Camera,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<SceneList>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiplayer: bool,
}

impl Launch {
    pub fn load(root: &Path) -> Result<Self, Box<dyn Error>> {
        let launch: Self = ron::from_str(&fs::read_to_string(root.join(MANIFEST))?)?;
        if !launch.camera.eye.is_finite()
            || !launch.camera.yaw.is_finite()
            || launch.camera.pitch.abs() > 1.58
            || !launch.camera.pitch.is_finite()
        {
            return Err("Invalid game manifest or camera".into());
        }
        match (launch.format, &launch.project) {
            (FORMAT, None) => {}
            (2, Some(list)) => list.validate()?,
            _ => return Err("Unsupported game manifest".into()),
        }
        Ok(launch)
    }

    pub fn start_scene(&self, root: &Path) -> Result<PathBuf, Box<dyn Error>> {
        let root = root.canonicalize()?;
        if let Some(project) = &self.project {
            return project.resolve(&root, &project.start);
        }
        let scene = root.join(SCENE).canonicalize()?;
        if !scene.starts_with(&root) || !scene.is_file() {
            return Err("Game scene must be a file inside the package".into());
        }
        Ok(scene)
    }
}

pub fn validate_windows_template(path: &Path) -> Result<(), Box<dyn Error>> {
    let mut file = fs::File::open(path)?;
    let mut dos = [0; 64];
    file.read_exact(&mut dos)?;
    if &dos[..2] != b"MZ" {
        return Err("Expected a Windows x64 Futty executable".into());
    }
    let offset = u32::from_le_bytes(dos[60..64].try_into()?);
    file.seek(SeekFrom::Start(u64::from(offset)))?;
    let mut pe = [0; 6];
    file.read_exact(&mut pe)?;
    if pe != *b"PE\0\0\x64\x86" {
        return Err("Expected a Windows x64 Futty executable".into());
    }
    Ok(())
}

pub fn export(
    source: &Path,
    destination: &Path,
    camera: Camera,
    executable: &Path,
) -> Result<(), Box<dyn Error>> {
    export_package(source, destination, camera, executable, None)
}

pub fn export_package(
    source: &Path,
    destination: &Path,
    camera: Camera,
    executable: &Path,
    server: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    if let Some(server) = server {
        validate_windows_template(server)?;
    }
    let mut files = vec![("Game.exe", executable)];
    files.extend(server.map(|path| (SERVER, path)));
    export_files(source, destination, camera, &files, server.is_some())
}

pub fn validate_linux_server_template(path: &Path) -> Result<(), Box<dyn Error>> {
    let invalid = "Expected a Linux x86-64 Futty server executable";
    let mut file = fs::File::open(path)?;
    let mut header = [0; 64];
    file.read_exact(&mut header).map_err(|error| {
        if error.kind() == std::io::ErrorKind::UnexpectedEof {
            std::io::Error::new(std::io::ErrorKind::InvalidData, invalid)
        } else {
            error
        }
    })?;
    let elf_type = u16::from_le_bytes(header[16..18].try_into()?);
    let machine = u16::from_le_bytes(header[18..20].try_into()?);
    let version = u32::from_le_bytes(header[20..24].try_into()?);
    let entry = u64::from_le_bytes(header[24..32].try_into()?);
    let program_offset = u64::from_le_bytes(header[32..40].try_into()?);
    let program_size = u16::from_le_bytes(header[54..56].try_into()?);
    let program_count = u16::from_le_bytes(header[56..58].try_into()?);
    let file_size = file.metadata()?.len();
    if !header.starts_with(b"\x7fELF\x02\x01\x01")
        || !matches!(header[7], 0 | 3)
        || !matches!(elf_type, 2 | 3)
        || machine != 62
        || version != 1
        || entry == 0
        || program_offset < header.len() as u64
        || program_size != 56
        || program_count == 0
        || program_offset
            .checked_add(u64::from(program_size) * u64::from(program_count))
            .is_none_or(|end| end > file_size)
    {
        return Err(invalid.into());
    }
    Ok(())
}

pub fn export_linux_server(
    source: &Path,
    destination: &Path,
    server: &Path,
) -> Result<(), Box<dyn Error>> {
    validate_linux_server_template(server)?;
    export_files(
        source,
        destination,
        Camera::default(),
        &[(LINUX_SERVER, server)],
        true,
    )
}

fn export_files(
    source: &Path,
    destination: &Path,
    camera: Camera,
    executables: &[(&str, &Path)],
    multiplayer: bool,
) -> Result<(), Box<dyn Error>> {
    if destination.try_exists()? || destination.symlink_metadata().is_ok() {
        return Err("Choose a new output folder. The destination already exists.".into());
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let stage = tempfile::Builder::new()
        .prefix(".futty-build-")
        .tempdir_in(parent)?;
    let project = if is_project(source) {
        let project = Project::load(source)?;
        let mut list = project.list().clone();
        for (index, (id, entry)) in list.scenes.iter_mut().enumerate() {
            let folder = format!("Scenes/{index}");
            fs::create_dir_all(stage.path().join(&folder))?;
            *entry = format!("{folder}/{SCENE}");
            copy_scene(&project.resolve(id)?, &stage.path().join(&*entry))
                .map_err(|error| format!("Scene {id}: {error}"))?;
        }
        Some(list)
    } else {
        copy_scene(source, &stage.path().join(SCENE))?;
        None
    };
    let launch = Launch {
        format: if project.is_some() { 2 } else { FORMAT },
        camera,
        project,
        multiplayer,
    };
    fs::write(stage.path().join(MANIFEST), ron::to_string(&launch)?)?;
    for (name, executable) in executables {
        let output = stage.path().join(name);
        fs::copy(executable, &output)?;
        #[cfg(unix)]
        if *name == LINUX_SERVER {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&output, fs::Permissions::from_mode(0o755))?;
        }
    }
    if destination.try_exists()? || destination.symlink_metadata().is_ok() {
        return Err("Choose a new output folder. The destination already exists.".into());
    }
    fs::rename(stage.path(), destination)?;
    Ok(())
}

fn keeps_prefabs(scene: &Scene) -> bool {
    scene.entities.iter().any(|object| object.script.is_some())
}

pub fn packaged_assets(scene: &Scene) -> impl Iterator<Item = &Asset> {
    let keeps_prefabs = keeps_prefabs(scene);
    let objects = scene.entities.iter().chain(
        scene
            .prefabs
            .values()
            .filter(move |_| keeps_prefabs)
            .flat_map(|prefab| &prefab.entities),
    );
    let mut used: HashSet<_> = scene.hud.iter().filter_map(|widget| widget.image).collect();
    used.extend(scene.tilemaps.values().map(|map| map.texture));
    let mut materials = HashSet::new();
    for object in objects {
        used.extend(object.asset_references().map(|(_, asset)| asset));
        if let Some(id) = object.material {
            materials.insert(id);
        }
    }
    used.extend(
        materials
            .iter()
            .filter_map(|id| scene.materials.get(id)?.texture),
    );
    scene
        .assets
        .iter()
        .filter(move |asset| used.contains(&asset.id))
}

fn copy_scene(source: &Path, entry: &Path) -> Result<(), Box<dyn Error>> {
    let mut scene = Scene::load(source)?;
    let used: HashSet<_> = packaged_assets(&scene).map(|asset| asset.id).collect();
    for object in &mut scene.entities {
        object.prefab = None;
    }
    if keeps_prefabs(&scene) {
        for prefab in scene.prefabs.values_mut() {
            prefab.source = None;
        }
    } else {
        scene.prefabs.clear();
    }
    let referenced_materials: HashSet<_> = scene
        .referenced_objects()
        .filter_map(|object| object.material)
        .collect();
    scene
        .materials
        .retain(|id, _| referenced_materials.contains(id));
    scene.assets.retain(|asset| used.contains(&asset.id));
    scene.script_sources.retain(|id, _| used.contains(id));
    let mut audio = Audio::default();
    for asset in &scene.assets {
        if let Some(source_code) = scene.script_sources.get(&asset.id) {
            check_script(asset, source_code)?;
            continue;
        }
        let bytes = futty_assets::read_saved(source, asset)
            .map_err(|error| format!("{}: {error}", asset.name))?;
        validate_asset(&scene, asset, &bytes, &mut audio)
            .map_err(|error| format!("{}: {error}", asset.name))?;
        futty_assets::save(entry, asset, &bytes)?;
    }
    scene.save_packaged(entry)
}

fn validate_asset(
    scene: &Scene,
    asset: &Asset,
    bytes: &[u8],
    audio: &mut Audio,
) -> Result<(), Box<dyn Error>> {
    match asset.kind {
        AssetKind::Model => {
            futty_assets::model_with_clips(bytes, scene.model_animation_references(asset.id))?;
        }
        AssetKind::Texture => {
            futty_assets::png(bytes)?;
        }
        AssetKind::Script => check_script(asset, futty_assets::script_source(bytes)?)?,
        AssetKind::Wav | AssetKind::Ogg => audio.load(asset.id, asset.kind.extension(), bytes)?,
    }
    Ok(())
}

fn check_script(asset: &Asset, source: &str) -> Result<(), Box<dyn Error>> {
    futty_runtime::inspect_script(source)
        .map(|_| ())
        .map_err(|error| format!("{}: {error}", asset.name).into())
}
