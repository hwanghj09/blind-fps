use std::{
    error::Error,
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use futty_core::{Asset, AssetKind, Light, LightKind, Surface};
use futty_runtime::{
    Animation, AudioSource, AudioStart, Body, CharacterController, GameInput, HudKind, HudWidget,
    InputAction, Interaction, Material, Motion, Object, Scene, ScriptValue,
};
use glam::{Quat, Vec2, Vec3};
use rmcp::ErrorData;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    GameClient, camera_object, io_error, network_hud_bindings, network_objects, network_players,
    play::local_server::with_loopback_server, scripts,
};

pub(super) const ID: &str = "signal_relay_3d";
const ASSET_BASE: u128 = 0x5c16e178_6828_4b31_83f1_84272ccf0000;

pub(super) fn scene(path: &Path) -> Result<Scene, ErrorData> {
    let mut scene = Scene::default();
    scene.sky = false;
    scene.local_coop = true;
    scene.entities.clear();
    let assets: [(&str, AssetKind, &[u8]); 5] = [
        (
            "Beacon Bot",
            AssetKind::Model,
            include_bytes!(
                "../../../examples/animation-playground/Assets/Futty/6c5cb6d0-3ec5-4142-8af3-368c0c033dde.glb"
            ),
        ),
        (
            "Slate deck",
            AssetKind::Texture,
            include_bytes!("../templates/signal-relay/deck.png"),
        ),
        (
            "Relay panel",
            AssetKind::Texture,
            include_bytes!("../templates/signal-relay/hud.png"),
        ),
        (
            "Activation chime",
            AssetKind::Wav,
            include_bytes!("../templates/signal-relay/signal.wav"),
        ),
        (
            "Maintenance theme",
            AssetKind::Wav,
            include_bytes!("../templates/signal-relay/ambience.wav"),
        ),
    ];
    let [model, deck, panel, chime, music] =
        [1, 2, 3, 4, 5].map(|index| Uuid::from_u128(ASSET_BASE + index));
    for (id, (name, kind, bytes)) in [model, deck, panel, chime, music].into_iter().zip(assets) {
        let asset = Asset {
            id,
            name: name.into(),
            kind,
        };
        futty_assets::save(path, &asset, bytes).map_err(io_error)?;
        scene.assets.push(asset);
    }
    let folder = path
        .parent()
        .expect("template is staged in a project folder");
    for (name, content) in [
        (
            "art-direction.md",
            include_str!("../templates/signal-relay/art-direction.md"),
        ),
        (
            "asset-manifest.json",
            include_str!("../templates/signal-relay/asset-manifest.json"),
        ),
    ] {
        fs::write(folder.join(name), content).map_err(io_error)?;
    }
    let crew_script = scripts::register(
        &mut scene,
        "Crew motion".into(),
        include_str!("../templates/signal-relay/crew.rhai").into(),
    );
    let console_script = scripts::register(
        &mut scene,
        "Relay console".into(),
        include_str!("../templates/signal-relay/console.rhai").into(),
    );
    let gate_script = scripts::register(
        &mut scene,
        "Gate control".into(),
        include_str!("../templates/signal-relay/gate.rhai").into(),
    );
    let extract_script = scripts::register(
        &mut scene,
        "Crew extraction".into(),
        include_str!("../templates/signal-relay/extract.rhai").into(),
    );

    let mut overview = camera_object("Bay overview".into(), [7.5, 6.9, 9.7], [0.0, 0.7, -0.25])?;
    overview.audio_source = Some(AudioSource {
        looping: true,
        volume: 0.22,
        ..AudioSource::new(music)
    });
    scene.main_camera = Some(overview.uuid);
    scene.entities.push(overview);

    let mut floor = solid(
        "Patterned deck",
        [0.0, -0.17, -0.35],
        [9.0, 0.34, 12.5],
        [0.8, 0.91, 1.0],
    );
    floor.texture = Some(deck);
    scene.entities.push(floor);
    for (name, at, size, color) in [
        (
            "West wall",
            [-4.45, 1.1, -0.35],
            [0.22, 2.2, 12.5],
            [0.14, 0.21, 0.30],
        ),
        (
            "East wall",
            [4.45, 1.1, -0.35],
            [0.22, 2.2, 12.5],
            [0.14, 0.21, 0.30],
        ),
        (
            "Bulkhead",
            [0.0, 1.2, -6.45],
            [9.0, 2.4, 0.22],
            [0.18, 0.25, 0.32],
        ),
        (
            "Entry rail",
            [0.0, 0.2, 5.8],
            [9.0, 0.4, 0.16],
            [0.28, 0.38, 0.45],
        ),
        (
            "Gate header",
            [0.0, 2.7, -1.15],
            [9.0, 0.55, 0.68],
            [0.37, 0.46, 0.54],
        ),
    ] {
        scene.entities.push(solid(name, at, size, color));
    }
    let mut gate = solid(
        "Safety shutter",
        [0.0, 1.23, -1.15],
        [8.7, 2.46, 0.28],
        [0.44, 0.51, 0.57],
    );
    gate.tags = vec!["relay_gate".into(), "network_sync".into()];
    gate.texture = Some(deck);
    scripts::assign(&mut gate, Some(gate_script));
    scene.entities.push(gate);

    for (owner, x, tint) in [
        ("cyan", -1.85, [0.26, 0.93, 0.96]),
        ("amber", 1.85, [1.0, 0.68, 0.31]),
    ] {
        let avatar_tag = format!("avatar_{owner}");
        let mut player =
            camera_object(format!("{owner} operator"), [x, 1.55, 4.0], [x, 1.55, 0.0])?;
        player.tags = vec![owner.into(), "relay_crew".into()];
        player.color = tint;
        player.character = Some(CharacterController {
            origin_height: 1.55,
            speed: 3.6,
            ..Default::default()
        });
        scripts::assign(&mut player, Some(crew_script));
        player
            .script_fields
            .insert("avatar".into(), ScriptValue::Text(avatar_tag.clone()));
        let player_id = player.uuid;
        scene.entities.push(player);

        let mut avatar = prop(
            &format!("{owner} Beacon Bot"),
            [0.0, -1.55, 0.0],
            [0.78; 3],
            tint,
        );
        avatar.parent = Some(player_id);
        avatar.tags = vec![avatar_tag, "network_sync".into()];
        avatar.mesh = Some(model);
        avatar.animation = Some(Animation::default());
        scripts::assign(&mut avatar, Some(crew_script));
        scene.entities.push(avatar);

        scene.entities.push(prop(
            &format!("{owner} station base"),
            [x, 0.58, 1.05],
            [0.70, 1.16, 0.62],
            tint.map(|part| part * 0.40),
        ));
        let mut console = prop(
            &format!("{owner} relay console"),
            [x, 1.55, 1.05],
            [0.38; 3],
            tint,
        );
        console.tags = vec![
            "relay_console".into(),
            "network_sync".into(),
            "network_animation_audio".into(),
        ];
        console.mesh = Some(model);
        console.animation = Some(Animation::default());
        console.interaction = Some(Interaction {
            prompt: format!("Activate {owner} relay"),
            range: 2.1,
        });
        console.audio_source = Some(AudioSource {
            start: AudioStart::Manual,
            volume: 0.48,
            ..AudioSource::new(chime)
        });
        scripts::assign(&mut console, Some(console_script));
        console
            .script_fields
            .insert("owner".into(), ScriptValue::Text(owner.into()));
        scene.entities.push(console);

        let material = Uuid::new_v4();
        scene.materials.insert(
            material,
            Material {
                name: format!("{owner} lane light"),
                color: tint,
                surface: Surface {
                    emission: tint,
                    emission_strength: 0.35,
                    ..Default::default()
                },
                texture: None,
            },
        );
        let mut strip = prop(
            &format!("{owner} floor guide"),
            [x, 0.018, 2.65],
            [0.075, 0.035, 2.1],
            tint,
        );
        strip.material = Some(material);
        scene.entities.push(strip);
        let mut light = prop(
            &format!("{owner} station light"),
            [x, 2.75, 1.3],
            [1.0; 3],
            tint,
        );
        light.light = Some(Light {
            color: tint,
            intensity: 2.7,
            range: 4.5,
            ..Light::new(LightKind::Point)
        });
        scene.entities.push(light);
    }

    let mint = [0.20, 0.85, 0.61];
    let mut pad = prop(
        "Extraction pad",
        [0.0, 0.035, -4.25],
        [5.65, 0.07, 1.32],
        mint,
    );
    scripts::assign(&mut pad, Some(extract_script));
    scene.entities.push(pad);
    let mut light = prop("Cool overhead light", [0.0, 4.8, 4.0], [1.0; 3], [1.0; 3]);
    light.transform.rotation = Quat::from_rotation_x(-0.85);
    light.light = Some(Light {
        color: [0.80, 0.89, 1.0],
        intensity: 1.4,
        ..Light::new(LightKind::Directional)
    });
    scene.entities.push(light);
    let mut hud_panel = HudWidget::new(HudKind::Image);
    hud_panel.image = Some(panel);
    hud_panel.size = Vec2::new(192.0, 56.0);
    scene.hud.push(hud_panel);
    let mut relays = HudWidget::new(HudKind::Text);
    relays.label = "RELAYS / 2".into();
    relays.binding = "relays".into();
    relays.offset.x = 29.0;
    relays.size = Vec2::new(166.0, 56.0);
    scene.hud.push(relays);
    let mut stage = HudWidget::new(HudKind::Text);
    stage.label.clear();
    stage.binding = "stage".into();
    stage.anchor = futty_runtime::HudAnchor::BottomLeft;
    stage.size = Vec2::new(360.0, 42.0);
    stage.text_size = 17.0;
    scene.hud.push(stage);
    Ok(scene)
}

fn prop(name: &str, position: [f32; 3], size: [f32; 3], color: [f32; 3]) -> Object {
    let mut object = Object::cube(name.into(), Vec3::from_array(position));
    object.transform.scale = Vec3::from_array(size);
    object.color = color;
    object.spin = false;
    object
}

fn solid(name: &str, position: [f32; 3], size: [f32; 3], color: [f32; 3]) -> Object {
    let mut object = prop(name, position, size, color);
    object.body = Some(Body {
        motion: Motion::Fixed,
        ..Default::default()
    });
    object
}

pub(super) fn verify_network(path: &Path) -> Result<Value, Box<dyn Error>> {
    let scene = Scene::load(path)?;
    let slots = network_players(&scene)?;
    let players: [Uuid; 2] = slots
        .into_iter()
        .map(|slot| scene.entities[slot].uuid)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Signal Relay requires two clients")?;
    let world = network_objects(&scene)?;
    let tracked: Vec<_> = world
        .iter()
        .map(|&index| scene.entities[index].uuid)
        .collect();
    let tagged = |tag: &str| {
        scene
            .entities
            .iter()
            .find(|object| object.tags.iter().any(|value| value == tag))
            .map(|object| object.uuid)
            .ok_or("Signal Relay is missing a required object")
    };
    let gate = tagged("relay_gate")?;
    let avatars = [tagged("avatar_cyan")?, tagged("avatar_amber")?];
    let consoles: [Uuid; 2] = scene
        .entities
        .iter()
        .filter(|object| object.tags.iter().any(|tag| tag == "relay_console"))
        .map(|object| object.uuid)
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Signal Relay needs two consoles")?;
    let looping_music = scene.entities.iter().any(|object| {
        object
            .audio_source
            .is_some_and(|source| source.start == AudioStart::OnPlay && source.looping)
    });
    let animation_cues = scene
        .entities
        .iter()
        .filter(|object| {
            consoles.contains(&object.uuid)
                && object
                    .audio_source
                    .is_some_and(|source| source.start == AudioStart::Manual && !source.looping)
                && object
                    .tags
                    .iter()
                    .any(|tag| tag == "network_animation_audio")
        })
        .count();
    if !looping_music || animation_cues != 2 {
        return Err(
            "Signal Relay is missing its background music or console audio bindings".into(),
        );
    }

    with_loopback_server(path, |address| {
        let make_client = || -> Result<_, Box<dyn Error>> {
            let mut client = GameClient::connect(address, None, players)?;
            client.track_world(tracked.clone())?;
            client.track_hud(network_hud_bindings(&scene));
            Ok(client)
        };
        let mut clients = [make_client()?, make_client()?];
        let idle = GameInput::default();
        let advance = GameInput {
            forward: true,
            ..Default::default()
        };
        let mut interact = GameInput::default();
        interact.actions[InputAction::Interact as usize].held = true;
        let hud = |client: &GameClient, count| {
            client
                .hud_values()
                .is_some_and(|hud| hud.get("relays") == Some(&ScriptValue::Number(count)))
        };
        let sees_gate = |client: &GameClient, active| {
            client
                .world_pages()
                .flat_map(|page| &page.objects)
                .any(|object| object.id == gate && object.active == active)
        };
        let sees_clip = |client: &GameClient, id, clip, looping| {
            client
                .world_pages()
                .flat_map(|page| &page.objects)
                .any(|object| {
                    object.id == id
                        && object
                            .animation
                            .is_some_and(|state| state.0 == clip && state.2 == looping)
                })
        };

        drive(
            &mut clients,
            "connect with both relays off",
            [&idle, &idle],
            |clients| {
                clients.iter().all(|client| {
                    hud(client, 0.0)
                        && sees_gate(client, true)
                        && client.snapshot().is_some_and(|state| {
                            state.players.iter().all(|player| player.connected)
                        })
                })
            },
        )?;
        clients.sort_by_key(|client| client.player() == Some(players[1]));
        drive(
            &mut clients,
            "walk and approach matching consoles",
            [&advance, &advance],
            |clients| {
                clients.iter().zip(consoles).all(|(client, id)| {
                    client
                        .snapshot()
                        .is_some_and(|state| state.focus == Some(id))
                }) && clients
                    .iter()
                    .all(|client| avatars.iter().all(|&id| sees_clip(client, id, 1, true)))
            },
        )?;
        drive(
            &mut clients,
            "one console plays Signal while the gate stays shut",
            [&interact, &idle],
            |clients| {
                clients.iter().all(|client| {
                    hud(client, 1.0)
                        && sees_gate(client, true)
                        && sees_clip(client, consoles[0], 2, false)
                })
            },
        )?;
        drive(
            &mut clients,
            "both console signals open the gate",
            [&idle, &interact],
            |clients| {
                clients.iter().all(|client| {
                    hud(client, 2.0)
                        && sees_gate(client, false)
                        && consoles.iter().all(|&id| sees_clip(client, id, 2, false))
                })
            },
        )?;
        drive(
            &mut clients,
            "the first player crosses the shutter",
            [&advance, &idle],
            |clients| {
                clients[0]
                    .snapshot()
                    .and_then(|state| state.players[0].position)
                    .is_some_and(|position| position[2] < -3.7)
            },
        )?;
        if clients
            .iter()
            .any(|client| client.snapshot().is_some_and(|state| state.finished()))
        {
            return Err("Signal Relay finished before both players reached extraction".into());
        }
        drive(
            &mut clients,
            "both players win on the extraction pad",
            [&idle, &advance],
            |clients| {
                clients.iter().all(|client| {
                    client
                        .snapshot()
                        .is_some_and(|state| state.outcome.as_deref() == Some("success"))
                        && client.hud_values().and_then(|hud| hud.get("stage"))
                            == Some(&ScriptValue::Text("Crew extracted".into()))
                })
            },
        )?;
        Ok(
            json!({"passed":true,"clients":2,"relays":2,"walk_replicated":true,"signal_clips_replicated":2,
            "single_relay_left_gate_closed":true,"shared_extraction":true,"looping_music":looping_music,"animation_audio_cues":animation_cues}),
        )
    })
}

fn drive(
    clients: &mut [GameClient; 2],
    stage: &str,
    inputs: [&GameInput; 2],
    passed: impl Fn(&[GameClient; 2]) -> bool,
) -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !passed(clients) {
        if Instant::now() >= deadline {
            return Err(format!("Signal Relay timed out while checking {stage}").into());
        }
        for (client, input) in clients.iter_mut().zip(inputs) {
            client.poll(Some(input))?;
        }
        thread::sleep(Duration::from_millis(8));
    }
    Ok(())
}
