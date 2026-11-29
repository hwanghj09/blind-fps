use std::{
    io::{BufRead, BufReader},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use futty_mcp::{
    DuelResult, GameClient, network_first_person, network_hud_bindings, network_objects,
    network_players,
};
use futty_runtime::{CharacterAim, GameInput, InputAction, Object, Scene, ScriptValue};
use glam::{Quat, Vec3};
use serde_json::{Value, json};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn client(server: SocketAddr) -> UdpSocket {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.connect(server).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    socket
}

fn request(client: &UdpSocket, message: Value) -> Value {
    client.send(&serde_json::to_vec(&message).unwrap()).unwrap();
    let mut buffer = [0_u8; 1200];
    let size = client.recv(&mut buffer).unwrap();
    serde_json::from_slice(&buffer[..size]).unwrap()
}

fn start_server(scene: &Path) -> (Server, SocketAddrV4) {
    start_server_command(
        Command::new(env!("CARGO_BIN_EXE_futty-mcp"))
            .arg("--serve-local")
            .arg(scene)
            .arg("0"),
    )
}

fn start_server_command(command: &mut Command) -> (Server, SocketAddrV4) {
    let mut server = Server(command.stdout(Stdio::piped()).spawn().unwrap());
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddrV4 = line.trim().parse().expect("server startup address");
    assert!(address.ip().is_loopback());
    (server, address)
}

fn example_scene() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/local-multiplayer/Two Players.futty.scene.ron")
}

#[cfg(any(windows, all(target_os = "linux", target_arch = "x86_64")))]
#[test]
fn relocated_server_package_loads_its_scene_and_admits_two_clients() {
    let source = example_scene().with_file_name("Multiplayer Lab.futty.project.ron");
    let server = Path::new(env!("CARGO_BIN_EXE_futty-mcp"));
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("Package");
    #[cfg(windows)]
    let server_name = {
        futty_build::export_package(&source, &package, Default::default(), server, Some(server))
            .unwrap();
        futty_build::SERVER
    };
    #[cfg(target_os = "linux")]
    let server_name = {
        use std::os::unix::fs::PermissionsExt;

        futty_build::export_linux_server(&source, &package, server).unwrap();
        let mode = std::fs::metadata(package.join(futty_build::LINUX_SERVER))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(!package.join("Game.exe").exists());
        futty_build::LINUX_SERVER
    };
    let relocated = dir.path().join("Moved Package");
    std::fs::rename(&package, &relocated).unwrap();
    let (_server, address) = start_server_command(
        Command::new(relocated.join(server_name))
            .args(["--host-local", "0"])
            .current_dir(dir.path()),
    );
    let mut joins = Vec::new();
    let peers = [client(address.into()), client(address.into())];
    for peer in &peers {
        let join = request(peer, json!({"op":"join","version":1}));
        assert_eq!(join["snapshot"]["players"][0]["a"][0], 0);
        assert_eq!(join["snapshot"]["world_objects"], 1);
        joins.push(join);
    }
    assert_ne!(joins[0]["player_id"], joins[1]["player_id"]);
    assert_eq!(joins[1]["snapshot"]["players"][0]["connected"], true);
    assert_eq!(joins[1]["snapshot"]["players"][1]["connected"], true);
}

#[test]
fn two_clients_move_independently_and_observe_the_same_authoritative_state() {
    let (_server, address) = start_server(&example_scene());
    let address = SocketAddr::V4(address);
    let one = client(address);
    let two = client(address);
    let extra = client(address);
    let join = || json!({"op":"join", "version":1});
    let first = request(&one, join());
    let second = request(&two, join());
    let a = &first["session_id"];
    let b = &second["session_id"];
    assert!(a.is_string() && b.is_string());
    assert_ne!(first["player_id"], second["player_id"]);
    assert_eq!(request(&one, join())["session_id"], *a);
    assert_eq!(request(&extra, join())["error"], "room_full");

    let input = |session: &Value, sequence, action| json!({"op":"input", "session_id":session, "sequence":sequence, "actions":[action]});
    let snapshot = |peer: &UdpSocket, session: &Value| {
        request(peer, json!({"op":"snapshot", "session_id":session}))
    };
    assert_eq!(snapshot(&one, b)["error"], "unknown_session");
    let first_move = request(&one, input(a, 1, "left"));
    let second_move = request(&two, input(b, 1, "right"));
    assert_eq!(first_move["accepted_sequence"], 1);
    assert_eq!(second_move["accepted_sequence"], 1);
    assert_eq!(request(&one, input(a, 1, "right"))["error"], "stale_input");
    let settle_tick = first_move["applies_at_tick"]
        .as_u64()
        .unwrap()
        .max(second_move["applies_at_tick"].as_u64().unwrap())
        + 16;
    let deadline = Instant::now() + Duration::from_secs(3);
    let state = loop {
        let state = snapshot(&one, a)["snapshot"].clone();
        if state["tick"].as_u64().unwrap() >= settle_tick {
            break state;
        }
        assert!(Instant::now() < deadline, "server did not advance");
    };
    assert_eq!(state["players"], snapshot(&two, b)["snapshot"]["players"]);
    assert_eq!(
        state["players"][0]["applied_input"],
        json!({"sequence":1,"since_tick":first_move["applies_at_tick"]})
    );
    assert_eq!(
        state["players"][1]["applied_input"],
        json!({"sequence":1,"since_tick":second_move["applies_at_tick"]})
    );
    assert!(state["players"][0]["position"][0].as_f64().unwrap() < -2.5);
    assert!(state["players"][1]["position"][0].as_f64().unwrap() > 2.5);
    assert_eq!(state["players"][0]["health"]["current"], 100.0);

    assert_eq!(
        request(&two, json!({"op":"leave", "session_id":b}))["left"],
        true
    );
    let rejoined = request(&two, join());
    assert_eq!(rejoined["player_id"], second["player_id"]);
    assert_ne!(rejoined["session_id"], *b);
    assert_eq!(snapshot(&two, b)["error"], "unknown_session");
    assert_eq!(
        rejoined["snapshot"]["players"][1]["position"],
        state["players"][1]["position"]
    );
}

#[test]
fn graphical_client_transport_applies_keyboard_actions_for_its_own_player() {
    let path = example_scene();
    let scene = Scene::load(&path).unwrap();
    let players = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ]
    .map(|index| scene.entities[index].uuid);
    let (_server, address) = start_server(&path);
    let mut left = GameClient::connect(address, None, players).unwrap();
    let mut right = GameClient::connect(address, None, players).unwrap();
    let inputs = [
        GameInput {
            left: true,
            ..Default::default()
        },
        GameInput {
            right: true,
            ..Default::default()
        },
    ];
    let deadline = Instant::now() + Duration::from_secs(4);
    let moved = |client: &GameClient| {
        client.snapshot().is_some_and(|state| {
            state.players[0].position.is_some_and(|pos| pos[0] < -2.3)
                && state.players[1].position.is_some_and(|pos| pos[0] > 2.3)
        })
    };
    loop {
        left.poll(Some(&inputs[0])).unwrap();
        if left.player().is_some() {
            right.poll(Some(&inputs[1])).unwrap();
        }
        if moved(&left) && moved(&right) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both clients must observe both moves"
        );
        thread::sleep(Duration::from_millis(8));
    }
    assert_eq!(left.player(), Some(players[0]));
    assert_eq!(right.player(), Some(players[1]));
}

#[test]
fn two_clients_replicate_moving_and_hidden_objects_across_packets() {
    let base = example_scene().with_file_name("Network Props.futty.scene.ron");
    let mut scene = Scene::load(&base).unwrap();
    for i in 0..3 {
        let mut object = Object::cube(format!("Extra {i}"), glam::Vec3::X * i as f32);
        object.tags.push("network_sync".into());
        scene.entities.push(object);
    }
    let ids: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let players = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ]
    .map(|index| scene.entities[index].uuid);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Network Props.ron");
    scene.save_new(&path).unwrap();
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(ids.clone()).unwrap();
        client.track_spawns(true);
        client
    });
    let intruder = client(address.into());
    assert_eq!(
        request(
            &intruder,
            json!({
                "op": "world", "session_id": uuid::Uuid::nil(), "page": 0
            })
        )["error"],
        "unknown_session"
    );

    let mut toggle = GameInput::default();
    toggle.actions[InputAction::Interact as usize].held = true;
    let deadline = Instant::now() + Duration::from_secs(4);
    let mut ready = false;
    loop {
        clients[0].poll(ready.then_some(&toggle)).unwrap();
        if clients[0].player().is_some() {
            clients[1].poll(None).unwrap();
        }
        let observed = |client: &GameClient, signal_active| {
            let objects: Vec<_> = client
                .world_pages()
                .flat_map(|page| &page.objects)
                .collect();
            objects
                .iter()
                .map(|object| object.id)
                .eq(ids.iter().copied())
                && objects[0]
                    .position
                    .is_some_and(|position| position[0].abs() > 0.2)
                && objects[1].active == signal_active
        };
        if !ready {
            ready = clients.iter().all(|client| observed(client, true));
        } else if clients.iter().all(|client| observed(client, false)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both clients must receive motion and visibility on both pages"
        );
        thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn network_object_range_follows_each_player_in_world_space() {
    let base = example_scene().with_file_name("Network Props.futty.scene.ron");
    let mut scene = Scene::load(&base).unwrap();
    let players = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ]
    .map(|index| scene.entities[index].uuid);
    let parent = Object::cube("Signal parent".into(), Vec3::new(-2.0, 0.0, 0.0));
    let signal = scene
        .entities
        .iter_mut()
        .find(|object| object.name == "Signal")
        .unwrap();
    signal.parent = Some(parent.uuid);
    signal.transform.translation = Vec3::Z * 20.0;
    let signal_id = signal.uuid;
    signal.tags.push("network_range_2".into());
    scene.entities.push(parent);
    let ids: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Interest Range.ron");
    scene.save_new(&path).unwrap();
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(ids.clone()).unwrap();
        client.track_spawns(true);
        client
    });
    let wait_for_range = |clients: &mut [GameClient; 2], action: Option<InputAction>, outside| {
        let mut input = GameInput::default();
        if let Some(action) = action {
            input.actions[action as usize].held = true;
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        let observed = |client: &GameClient, outside| {
            let mut objects = client.world_pages().flat_map(|page| &page.objects);
            objects
                .next()
                .is_some_and(|global| global.active && global.position.is_some())
                && objects
                    .find(|object| object.id == signal_id)
                    .is_some_and(|signal| {
                        signal.outside_interest == outside
                            && signal.active != outside
                            && if outside {
                                signal.position.is_none()
                                    && signal.rotation.is_none()
                                    && signal.animation.is_none()
                            } else {
                                signal.position == Some([0.0, 0.0, 20.0])
                            }
                    })
        };
        loop {
            clients[0].poll(None).unwrap();
            if clients[0].player() == Some(players[0]) {
                clients[1].poll(Some(&input)).unwrap();
            }
            if clients[1].player() == Some(players[1])
                && observed(&clients[0], false)
                && observed(&clients[1], outside)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "second player outside range: {outside}"
            );
            thread::sleep(Duration::from_millis(8));
        }
    };
    wait_for_range(&mut clients, None, true);
    wait_for_range(&mut clients, Some(InputAction::MoveLeft), false);
    wait_for_range(&mut clients, Some(InputAction::MoveRight), true);
}

#[test]
fn network_prefab_spawn_and_despawn_reach_existing_and_late_clients() {
    let path = example_scene().with_file_name("Network Props.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let players = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ]
    .map(|index| scene.entities[index].uuid);
    let ids: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let (_server, address) = start_server(&path);
    let connect = || {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(ids.clone()).unwrap();
        client.track_spawns(true);
        client
    };
    let mut first = connect();
    let mut second = connect();
    let mut toggle = GameInput::default();
    toggle.actions[InputAction::Retry as usize].held = true;
    let deadline = Instant::now() + Duration::from_secs(6);
    let spawned = |client: &GameClient| {
        client
            .spawn_snapshot()?
            .instances
            .first()
            .map(|instance| (instance.id, instance.prefab))
    };
    let expected = loop {
        first.poll(Some(&toggle)).unwrap();
        if first.player().is_some() {
            second.poll(None).unwrap();
        }
        if let Some(root) = spawned(&first)
            && spawned(&second) == Some(root)
        {
            break root;
        }
        assert!(Instant::now() < deadline, "both clients must see the spawn");
        thread::sleep(Duration::from_millis(8));
    };
    assert!(scene.prefabs[&expected.1].entities.len() > 1);
    drop(second);
    while first
        .snapshot()
        .is_none_or(|state| state.players[1].connected)
    {
        first.poll(None).unwrap();
        assert!(
            Instant::now() < deadline,
            "the departed player slot must be released"
        );
        thread::sleep(Duration::from_millis(8));
    }
    let mut late = connect();
    loop {
        first.poll(None).unwrap();
        late.poll(None).unwrap();
        if spawned(&late) == Some(expected) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the late joiner must see the existing spawn"
        );
        thread::sleep(Duration::from_millis(8));
    }
    // Deliver a release before sending the next press.
    for _ in 0..8 {
        first.poll(None).unwrap();
        late.poll(None).unwrap();
        thread::sleep(Duration::from_millis(8));
    }
    loop {
        first.poll(Some(&toggle)).unwrap();
        late.poll(None).unwrap();
        if spawned(&first).is_none() && spawned(&late).is_none() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "both clients must see the despawn"
        );
        thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn network_prefab_range_replicates_the_same_instance_after_reentry() {
    let base = example_scene().with_file_name("Network Props.futty.scene.ron");
    let mut scene = Scene::load(&base).unwrap();
    let players = network_players(&scene).unwrap();
    let player_ids = [players[0], players[1]].map(|index| scene.entities[index].uuid);
    let player_script = scene.entities[players[0]].script.unwrap();
    let (&scoped_id, template) = scene.prefabs.iter().next().unwrap();
    let global_id = uuid::Uuid::new_v4();
    let mut global = template.clone();
    global.name = "Global Beacon".into();
    scene.prefabs.insert(global_id, global);
    scene.prefabs.get_mut(&scoped_id).unwrap().entities[0]
        .tags
        .push("network_spawn_range_2".into());
    scene.script_sources.insert(
        player_script,
        r#"fn on_start(entity) {
            spawn_prefab("Relay Beacon", -0.5, 0.0, 20.0);
            spawn_prefab("Global Beacon", 0.0, -1.0, 0.0);
        }"#
        .into(),
    );
    let ids: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Prefab Range.ron");
    scene.save_new(&path).unwrap();
    let (_server, address) = start_server(&path);
    let mut clients = player_ids.map(|_| {
        let mut client = GameClient::connect(address, None, player_ids).unwrap();
        client.track_world(ids.clone()).unwrap();
        client.track_spawns(true);
        client
    });
    let observed = |client: &GameClient, prefab| {
        client
            .spawn_snapshot()?
            .instances
            .iter()
            .find(|spawn| spawn.prefab == prefab)
            .copied()
    };
    let mut root = None;
    for (direction, visible) in [
        (None, false),
        (Some(InputAction::MoveLeft), true),
        (Some(InputAction::MoveRight), false),
        (Some(InputAction::MoveLeft), true),
    ] {
        let mut input = GameInput::default();
        if let Some(direction) = direction {
            input.actions[direction as usize].held = true;
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            clients[0].poll(None).unwrap();
            if clients[0].player() == Some(player_ids[0]) {
                clients[1].poll(Some(&input)).unwrap();
            }
            if let (Some(first), Some(global)) = (
                observed(&clients[0], scoped_id),
                observed(&clients[0], global_id),
            ) && observed(&clients[1], global_id) == Some(global)
                && observed(&clients[1], scoped_id) == visible.then_some(first)
            {
                assert_eq!(first.position, [-0.5, 0.0, 20.0]);
                assert_eq!(*root.get_or_insert(first.id), first.id);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "second player expected prefab visibility {visible} with {direction:?}"
            );
            thread::sleep(Duration::from_millis(8));
        }
    }
}

#[test]
fn four_clients_share_one_claim_and_all_collect_their_matching_coins() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/four-player-coin-hunt/Four Player Coin Hunt.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let slots = network_players(&scene).unwrap();
    let players: [uuid::Uuid; 4] = slots
        .iter()
        .map(|&index| scene.entities[index].uuid)
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let coins: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(coins.clone()).unwrap();
        client.track_hud(network_hud_bindings(&scene));
        client
    });
    let neutral = || std::array::from_fn(|_| GameInput::default());
    drive_clients(&mut clients, "all four slots joining", |clients| {
        (!clients.iter().all(|client| {
            client
                .snapshot()
                .is_some_and(|state| state.players.iter().all(|player| player.connected))
        }))
        .then(neutral)
    });
    let mut joined: Vec<_> = clients
        .iter()
        .map(|client| client.player().unwrap())
        .collect();
    joined.sort_unstable();
    let mut expected = players;
    expected.sort_unstable();
    assert_eq!(joined, expected);
    let extra = client(address.into());
    assert_eq!(
        request(&extra, json!({"op":"join","version":1}))["error"],
        "room_full"
    );

    let score = |client: &GameClient| {
        client
            .hud_values()
            .and_then(|hud| match hud.get("team_coins") {
                Some(ScriptValue::Number(count)) => Some(*count as u32),
                _ => None,
            })
    };
    let visibility = |client: &GameClient| {
        client
            .world_pages()
            .flat_map(|page| page.objects.iter().map(|object| object.active))
            .collect::<Vec<_>>()
    };
    let move_for = |clients: &[GameClient; 4], outward: bool| {
        std::array::from_fn(|index| {
            let id = clients[index].player().unwrap();
            let slot = players.iter().position(|&player| player == id).unwrap();
            GameInput {
                left: (outward && slot == 0) || (!outward && slot == 1),
                right: (outward && slot == 1) || (!outward && slot == 0),
                forward: (outward && slot == 3) || (!outward && slot == 2),
                backward: (outward && slot == 2) || (!outward && slot == 3),
                ..Default::default()
            }
        })
    };
    drive_clients(
        &mut clients,
        "shared coin claimed once under competing input",
        |clients| {
            (!clients.iter().all(|client| {
                score(client) == Some(1) && visibility(client) == [false, true, true, true, true]
            }))
            .then(|| move_for(clients, false))
        },
    );
    drive_clients(
        &mut clients,
        "one matching coin per player and a shared victory",
        |clients| {
            (!clients.iter().all(|client| {
                score(client) == Some(5)
                    && visibility(client) == [false; 5]
                    && client
                        .snapshot()
                        .is_some_and(|state| state.outcome.as_deref() == Some("success"))
            }))
            .then(|| move_for(clients, true))
        },
    );
}

#[test]
fn co_op_coin_hunt_awards_contested_coin_once_and_both_clients_win() {
    let demo = example_scene().with_file_name("Co-op Coin Hunt.futty.scene.ron");
    let mut scene = Scene::load(&demo).unwrap();
    let indices = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ];
    // Both collectors request the center coin in the same server update.
    scene.entities[indices[0]].transform.translation.x = -0.35;
    scene.entities[indices[1]].transform.translation.x = 0.35;
    let players = indices.map(|i| scene.entities[i].uuid);
    let ids: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("Contested.ron");
    scene.save_new(&path).unwrap();
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(ids.clone()).unwrap();
        client.track_hud(network_hud_bindings(&scene));
        client
    });
    let coins = |client: &GameClient| {
        client
            .hud_values()
            .and_then(|hud| match hud.get("team_coins") {
                Some(ScriptValue::Number(count)) => Some(*count as u32),
                _ => None,
            })
    };
    let visibility = |client: &GameClient| {
        client
            .world_pages()
            .flat_map(|page| page.objects.iter().map(|object| object.active))
            .collect::<Vec<_>>()
    };
    let deadline = Instant::now() + Duration::from_secs(6);
    let left = GameInput {
        left: true,
        ..Default::default()
    };
    let right = GameInput {
        right: true,
        ..Default::default()
    };
    // Assign the teal slot before joining the second connection.
    while clients[0].player().is_none() {
        clients[0].poll(None).unwrap();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(8));
    }
    let mut phase = 0;
    loop {
        let inputs = match phase {
            0 => [None, None],
            1 => [Some(&right), None],
            _ => [Some(&left), Some(&right)],
        };
        for (client, input) in clients.iter_mut().zip(inputs) {
            client.poll(input).unwrap();
        }
        match phase {
            0 if clients.iter().all(|client| {
                coins(client) == Some(1) && visibility(client) == [false, true, true]
            }) =>
            {
                phase = 1
            }
            1 if clients[0].snapshot().is_some_and(|state| {
                state.players[0]
                    .position
                    .is_some_and(|position| position[0] >= 2.8)
            }) =>
            {
                assert!(
                    clients.iter().all(|client| coins(client) == Some(1)
                        && visibility(client) == [false, true, true])
                );
                phase = 2;
            }
            2 if clients.iter().all(|client| {
                coins(client) == Some(3)
                    && visibility(client) == [false, false, false]
                    && client
                        .snapshot()
                        .is_some_and(|state| state.outcome.as_deref() == Some("success"))
            }) =>
            {
                break;
            }
            _ => {}
        }
        assert!(
            Instant::now() < deadline,
            "unexpected Coin Hunt state at phase {phase}"
        );
        thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn personal_aim_is_replicated_and_controls_each_players_movement() {
    let path = example_scene().with_file_name("Sightline Walk.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let slots = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ];
    assert!(network_first_person(&scene, slots));
    let players = slots.map(|index| scene.entities[index].uuid);
    let (_server, address) = start_server(&path);
    let teal = client(address.into());
    let joined = request(&teal, json!({"op":"join","version":1}));
    assert_eq!(joined["player_id"], json!(players[0]));
    let session = &joined["session_id"];
    let input = |sequence, aim| {
        request(
            &teal,
            json!({"op":"input","session_id":session,"sequence":sequence,"actions":["forward"],"aim":aim}),
        )
    };
    // An absent and then a late packet must not change the latest absolute aim.
    assert_eq!(input(2, [450.0, 110.0])["accepted_sequence"], 2);
    assert_eq!(input(1, [-90.0, 0.0])["error"], "stale_input");

    let mut amber = GameClient::connect(address, None, players).unwrap();
    let aim = CharacterAim::from_degrees([-90.0, -20.0]).unwrap();
    let forward = GameInput {
        forward: true,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    let state = loop {
        amber.poll_with_aim(Some(&forward), Some(aim)).unwrap();
        if let Some(state) = amber.snapshot()
            && state.players[0].position.is_some_and(|p| p[0] > -1.6)
            && state.players[1].position.is_some_and(|p| p[0] < 1.6)
        {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "Independent aim-based movement failed"
        );
        thread::sleep(Duration::from_millis(8));
    };
    assert_eq!(amber.player(), Some(players[1]));
    let directions = std::array::from_fn(|slot| {
        Quat::from_array(state.players[slot].rotation.unwrap()) * Vec3::NEG_Z
    });
    let [teal_aim, amber_aim] = directions;
    assert!(teal_aim.x > 0.01 && (0.999..1.0).contains(&teal_aim.y));
    assert!(amber_aim.x < -0.93 && (amber_aim.y + 0.342).abs() < 0.002);
    assert!((state.players[0].position.unwrap()[2] - 3.2).abs() < 0.05);
    assert!((state.players[1].position.unwrap()[2] + 3.2).abs() < 0.05);

    let from_teal = request(&teal, json!({"op":"snapshot","session_id":session}));
    for (slot, player) in state.players.iter().enumerate() {
        assert_eq!(
            from_teal["snapshot"]["players"][slot]["rotation"],
            json!(player.rotation)
        );
    }
}

fn drive_clients<const N: usize>(
    clients: &mut [GameClient; N],
    stage: &str,
    mut next: impl FnMut(&[GameClient; N]) -> Option<[GameInput; N]>,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while let Some(inputs) = next(clients) {
        for (client, input) in clients.iter_mut().zip(&inputs) {
            client.poll(Some(input)).unwrap();
        }
        assert!(Instant::now() < deadline, "Timed out: {stage}");
        thread::sleep(Duration::from_millis(8));
    }
}

#[test]
fn relay_consoles_require_visible_targets_and_sync_cooperative_activation() {
    let path = example_scene().with_file_name("Relay Console.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let slots = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ];
    let players = slots.map(|index| scene.entities[index].uuid);
    let tracked: Vec<_> = network_objects(&scene)
        .unwrap()
        .into_iter()
        .map(|index| scene.entities[index].uuid)
        .collect();
    let [teal_console, amber_console, _gate] = tracked[..] else {
        panic!("expected two consoles and the gate");
    };
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(tracked.clone()).unwrap();
        client.track_hud(network_hud_bindings(&scene));
        client
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while clients[0].player() != Some(players[0]) {
        clients[0].poll(None).unwrap();
        assert!(Instant::now() < deadline, "teal player did not join");
        thread::sleep(Duration::from_millis(8));
    }

    let idle = GameInput::default();
    let mut interact = GameInput::default();
    interact.actions[InputAction::Interact as usize].held = true;
    let focus = |client: &GameClient| client.snapshot().and_then(|state| state.focus);
    let relays = |client: &GameClient, n| {
        client.hud_values().and_then(|hud| hud.get("relays")) == Some(&ScriptValue::Number(n))
    };
    let active_objects = |client: &GameClient| {
        client
            .world_pages()
            .flat_map(|page| &page.objects)
            .map(|object| object.active)
            .collect::<Vec<_>>()
    };
    drive_clients(
        &mut clients,
        "out-of-range presses leave both consoles active",
        |clients| {
            (!clients.iter().all(|client| {
                client.snapshot().is_some_and(|state| {
                    state
                        .players
                        .iter()
                        .all(|player| player.applied_input.is_some())
                }) && relays(client, 0.0)
                    && active_objects(client) == [true, true, true]
            }))
            .then(|| [interact.clone(), interact.clone()])
        },
    );
    assert_eq!(clients[1].player(), Some(players[1]));
    assert_eq!(clients.each_ref().map(focus), [None, None]);

    drive_clients(&mut clients, "approaching the console lanes", |clients| {
        let state = clients[0].snapshot().unwrap();
        let inputs = std::array::from_fn(|slot| GameInput {
            forward: state.players[slot].position.unwrap()[2] > 2.62,
            ..Default::default()
        });
        (inputs.iter().any(|input| input.forward) || focus(&clients[1]) != Some(amber_console))
            .then_some(inputs)
    });
    assert_eq!(focus(&clients[0]), None);
    assert_eq!(focus(&clients[1]), Some(amber_console));

    drive_clients(
        &mut clients,
        "only the unobstructed interaction registers",
        |clients| {
            (!clients.iter().all(|client| {
                relays(client, 1.0)
                    && active_objects(client) == [true, false, true]
                    && focus(client).is_none()
            }))
            .then(|| [interact.clone(), interact.clone()])
        },
    );
    assert_eq!(clients.each_ref().map(focus), [None, None]);

    drive_clients(
        &mut clients,
        "teal obtains line of sight after moving around the shield",
        |clients| {
            (focus(&clients[0]) != Some(teal_console)).then(|| {
                [
                    GameInput {
                        left: clients[0].snapshot().unwrap().players[0].position.unwrap()[0] > -2.7,
                        ..Default::default()
                    },
                    idle.clone(),
                ]
            })
        },
    );
    assert_eq!(focus(&clients[1]), None);

    for (yaw, target) in [(180.0, None), (0.0, Some(teal_console))] {
        let aim = CharacterAim::from_degrees([yaw, 0.0]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while focus(&clients[0]) != target {
            clients[0].poll_with_aim(Some(&idle), Some(aim)).unwrap();
            clients[1].poll(Some(&idle)).unwrap();
            assert!(
                Instant::now() < deadline,
                "focus did not follow the server's aim"
            );
            thread::sleep(Duration::from_millis(8));
        }
    }
    drive_clients(
        &mut clients,
        "both clients receive the unlocked gate and result",
        |clients| {
            (!clients.iter().all(|client| {
                client
                    .snapshot()
                    .is_some_and(|state| state.outcome.as_deref() == Some("success"))
                    && relays(client, 2.0)
                    && active_objects(client) == [false, false, false]
            }))
            .then(|| [interact.clone(), idle.clone()])
        },
    );
    assert_eq!(clients.each_ref().map(focus), [None, None]);
}

#[test]
fn beacon_motion_replicates_walk_signal_and_late_join_playback() {
    let path = example_scene().with_file_name("Beacon Motion.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let slots = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ];
    let players = slots.map(|index| scene.entities[index].uuid);
    let instructor = scene.entities[network_objects(&scene).unwrap()[0]].uuid;
    let bytes = futty_assets::read_saved(&path, &scene.assets[0]).unwrap();
    let model = futty_assets::model(&bytes).unwrap();
    let clips = model.rig.as_ref().unwrap().clips();
    assert_eq!(
        clips
            .iter()
            .map(|clip| clip.name.as_str())
            .collect::<Vec<_>>(),
        ["Idle", "Walk", "Signal"]
    );

    let (_server, address) = start_server(&path);
    let connect = || {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(vec![instructor]).unwrap();
        client
    };
    let mut clients = [connect(), connect()];
    let deadline = Instant::now() + Duration::from_secs(3);
    while clients[0].player() != Some(players[0]) {
        clients[0].poll(None).unwrap();
        assert!(Instant::now() < deadline, "teal beacon did not join");
        thread::sleep(Duration::from_millis(8));
    }
    let playback = |client: &GameClient, slot: usize| client.snapshot()?.players[slot].animation;
    let idle = GameInput::default();
    drive_clients(
        &mut clients,
        "the instructor loop and both idle animations",
        |clients| {
            (!clients.iter().all(|client| {
                client.player().is_some()
                    && matches!(playback(client, 0), Some((0, _, true)))
                    && matches!(playback(client, 1), Some((0, _, true)))
                    && client
                        .world_pages()
                        .flat_map(|page| &page.objects)
                        .any(|object| {
                            object.id == instructor
                                && matches!(object.animation, Some((2, 20.., true)))
                        })
            }))
            .then(|| [idle.clone(), idle.clone()])
        },
    );
    assert_eq!(clients[1].player(), Some(players[1]));
    let forward = GameInput {
        forward: true,
        ..Default::default()
    };
    drive_clients(&mut clients, "only the moving beacon walks", |clients| {
        (!clients.iter().all(|client| {
            matches!(playback(client, 0), Some((1, 50.., true)))
                && matches!(playback(client, 1), Some((0, _, true)))
        }))
        .then(|| [forward.clone(), idle.clone()])
    });

    let mut signal = GameInput::default();
    signal.actions[InputAction::Interact as usize].held = true;
    drive_clients(
        &mut clients,
        "a held interaction plays the signal once",
        |clients| {
            (!clients.iter().all(|client| {
                matches!(playback(client, 0), Some((0, _, true)))
                    && matches!(playback(client, 1), Some((2, 150.., false)))
            }))
            .then(|| [idle.clone(), signal.clone()])
        },
    );
    let elapsed = playback(&clients[1], 1).unwrap().1;
    clients[0] = connect();
    let deadline = Instant::now() + Duration::from_secs(2);
    while clients[1].snapshot().unwrap().players[0].connected {
        clients[1].poll(None).unwrap();
        assert!(Instant::now() < deadline, "teal beacon did not leave");
        thread::sleep(Duration::from_millis(8));
    }
    drive_clients(
        &mut clients,
        "a new connection sees the signal already in progress",
        |clients| {
            (!matches!(playback(&clients[0], 1), Some((2, ms, false)) if ms >= elapsed))
                .then(|| [idle.clone(), idle.clone()])
        },
    );
    assert_eq!(clients[0].player(), Some(players[0]));
    drive_clients(
        &mut clients,
        "the one-shot ends and both beacons idle again",
        |clients| {
            (!clients
                .iter()
                .all(|client| matches!(playback(client, 1), Some((0, _, true)))))
            .then(|| [idle.clone(), idle.clone()])
        },
    );
}

#[test]
fn duel_shots_respect_cover_and_replicate_health_and_the_winner() {
    let path = example_scene().with_file_name("Sightline Duel.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let slots = [
        scene.player_index().unwrap(),
        scene.local_player_two().unwrap(),
    ];
    let players = slots.map(|index| scene.entities[index].uuid);
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| GameClient::connect(address, None, players).unwrap());
    let idle = GameInput::default();
    let mut fire = GameInput::default();
    fire.actions[InputAction::Fire as usize].held = true;
    let deadline = Instant::now() + Duration::from_secs(3);
    while clients[0].player() != Some(players[0]) {
        clients[0].poll(None).unwrap();
        assert!(Instant::now() < deadline, "teal player did not join");
        thread::sleep(Duration::from_millis(8));
    }
    let shot = |client: &GameClient| client.snapshot()?.duel.as_ref()?.shots[0];
    drive_clients(
        &mut clients,
        "both clients observing a shot blocked by cover",
        |clients| {
            (!clients
                .iter()
                .all(|client| shot(client).is_some_and(|shot| !shot.hit)))
            .then(|| [fire.clone(), idle.clone()])
        },
    );
    assert_eq!(clients[1].player(), Some(players[1]));
    let blocked_tick = shot(&clients[0]).unwrap().tick;
    assert!(clients.iter().all(|client| {
        client
            .snapshot()
            .unwrap()
            .players
            .iter()
            .all(|player| player.health.as_ref().unwrap().current == 100.0)
    }));

    drive_clients(
        &mut clients,
        "both clients moving into the clear lane",
        |clients| {
            let snapshot = clients[0].snapshot().unwrap();
            let [teal, amber] =
                std::array::from_fn(|slot| snapshot.players[slot].position.unwrap()[0] < 1.55);
            (teal || amber).then(|| {
                [
                    GameInput {
                        right: teal,
                        ..Default::default()
                    },
                    GameInput {
                        left: amber,
                        ..Default::default()
                    },
                ]
            })
        },
    );
    drive_clients(&mut clients, "one authoritative hit", |clients| {
        (!clients
            .iter()
            .all(|client| shot(client).is_some_and(|shot| shot.hit)))
        .then(|| [fire.clone(), idle.clone()])
    });
    let hit_tick = shot(&clients[0]).unwrap().tick;
    assert!(hit_tick >= blocked_tick + 18);
    assert!(clients.iter().all(|client| {
        client.snapshot().unwrap().players[1]
            .health
            .as_ref()
            .unwrap()
            .current
            == 75.0
    }));

    drive_clients(
        &mut clients,
        "both clients receiving the same duel result",
        |clients| {
            (!clients.iter().all(|client| {
                client.snapshot().unwrap().duel.as_ref().unwrap().result
                    == Some(DuelResult::Winner(players[0]))
            }))
            .then(|| [fire.clone(), idle.clone()])
        },
    );
    for client in &clients {
        let snapshot = client.snapshot().unwrap();
        assert!(snapshot.finished());
        assert_eq!(snapshot.players[0].health.as_ref().unwrap().current, 100.0);
        assert_eq!(snapshot.players[1].health.as_ref().unwrap().current, 0.0);
        assert!(shot(client).unwrap().tick >= hit_tick + 54);
    }
}

#[test]
fn server_audio_retries_are_idempotent_and_rejoined_clients_restore_only_active_loops() {
    use futty_core::{Asset, AssetKind};
    use futty_mcp::NetworkAudioEvent;
    use futty_runtime::{
        AudioSource, AudioStart, CharacterController, CharacterMode, SceneDimension,
    };
    use uuid::Uuid;

    let mut scene = Scene::new(SceneDimension::TwoD);
    let clip = Uuid::new_v4();
    let script = Uuid::new_v4();
    scene.assets.extend([
        Asset {
            id: clip,
            name: "Tone".into(),
            kind: AssetKind::Wav,
        },
        Asset {
            id: script,
            name: "Controls".into(),
            kind: AssetKind::Script,
        },
    ]);
    scene.script_sources.insert(
        script,
        r#"
        fn on_update(entity, dt) {
            if input_pressed("Interact") {
                play_audio(entity);
                let chime = find_tag("chime");
                if chime != () { play_audio(chime); }
            }
            if input_pressed("Reload") { stop_audio(entity); }
        }
    "#
        .into(),
    );
    let players = [-1.0, 1.0].map(|x| {
        let mut player = Object::cube("Operator".into(), Vec3::X * x);
        player.tags.push("network_player".into());
        player.character = Some(CharacterController {
            mode: CharacterMode::TopDown2d,
            ..Default::default()
        });
        if x < 0.0 {
            player.script = Some(script);
            player.audio_source = Some(AudioSource {
                start: AudioStart::Manual,
                looping: true,
                volume: 0.5,
                ..AudioSource::new(clip)
            });
        }
        let id = player.uuid;
        scene.entities.push(player);
        id
    });
    let mut chime = Object::cube("Chime".into(), Vec3::Y);
    chime.tags.push("chime".into());
    chime.audio_source = Some(AudioSource {
        start: AudioStart::Manual,
        volume: 0.25,
        ..AudioSource::new(clip)
    });
    let chime_id = chime.uuid;
    scene.entities.push(chime);
    let expected_loop = NetworkAudioEvent::Play {
        object: players[0],
        clip,
        volume: 0.5,
        looping: true,
    };
    let expected_shot = NetworkAudioEvent::Play {
        object: chime_id,
        clip,
        volume: 0.25,
        looping: false,
    };
    let expected_stop = NetworkAudioEvent::Stop { object: players[0] };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("Audio.futty.scene.ron");
    scene.save_new(&path).unwrap();
    let (_server, address) = start_server(&path);
    let mut host = GameClient::connect(address, None, players).unwrap();
    host.track_audio();
    let deadline = Instant::now() + Duration::from_secs(3);
    while host.player().is_none() {
        host.poll(None).unwrap();
        assert!(Instant::now() < deadline, "host did not join");
        thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(host.player(), Some(players[0]));
    assert!(host.syncs_audio());
    let remote = client(SocketAddr::V4(address));
    let joined = request(&remote, json!({"op":"join","version":1}));
    let session = joined["session_id"].clone();
    let page = |session: &Value, next| {
        request(
            &remote,
            json!({"op":"audio","session_id":session,"next":next}),
        )["audio"]
            .clone()
    };
    let decode = |packet: &Value| {
        serde_json::from_value::<Vec<NetworkAudioEvent>>(packet["events"].clone()).unwrap()
    };
    assert!(decode(&page(&session, 0)).is_empty());
    let mut wait_audio = |action: InputAction, count| {
        let mut input = GameInput::default();
        input.actions[action as usize].held = true;
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut heard = Vec::new();
        while heard.len() < count {
            host.poll(Some(&input)).unwrap();
            heard.extend(host.drain_audio_events());
            assert!(Instant::now() < deadline, "no audio for {action:?}");
            thread::sleep(Duration::from_millis(4));
        }
        heard
    };
    assert_eq!(
        wait_audio(InputAction::Interact, 2),
        [expected_loop, expected_shot]
    );
    let lost = page(&session, 0);
    let retransmitted = page(&session, 0);
    assert_eq!(retransmitted, lost);
    assert_eq!(decode(&retransmitted), [expected_loop, expected_shot]);
    assert!(decode(&page(&session, 2)).is_empty());
    assert_eq!(
        request(&remote, json!({"op":"leave","session_id":session}))["left"],
        true
    );
    let rejoined = request(&remote, json!({"op":"join","version":1}));
    assert_ne!(rejoined["session_id"], session);
    assert_eq!(decode(&page(&rejoined["session_id"], 0)), [expected_loop]);
    assert_eq!(wait_audio(InputAction::Reload, 1), [expected_stop]);
    assert_eq!(decode(&page(&rejoined["session_id"], 1)), [expected_stop]);
}

#[test]
fn relay_gate_uses_3d_collisions_and_shared_cooperative_rules() {
    let path = example_scene().with_file_name("Relay Gate.futty.scene.ron");
    let scene = Scene::load(&path).unwrap();
    let players = [scene.player_index(), scene.local_player_two()]
        .map(|index| scene.entities[index.unwrap()].uuid);
    let gate = scene.entities[network_objects(&scene).unwrap()[0]].uuid;
    let (_server, address) = start_server(&path);
    let mut clients = players.map(|_| {
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_world(vec![gate]).unwrap();
        client.track_hud(network_hud_bindings(&scene));
        client
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    while clients[0].player() != Some(players[0]) {
        clients[0].poll(None).unwrap();
        assert!(Instant::now() < deadline, "teal player did not join");
        thread::sleep(Duration::from_millis(8));
    }

    let gate_active = |client: &GameClient| {
        client
            .world_pages()
            .flat_map(|page| &page.objects)
            .find(|object| object.id == gate)
            .map(|object| object.active)
    };
    let pads = |client: &GameClient, count| {
        client.hud_values().and_then(|hud| hud.get("pads")) == Some(&ScriptValue::Number(count))
    };
    let position = |clients: &[GameClient; 2], slot: usize| {
        clients[0].snapshot().unwrap().players[slot]
            .position
            .unwrap()
    };
    let idle = GameInput::default();
    let forward = GameInput {
        forward: true,
        ..Default::default()
    };
    drive_clients(&mut clients, "joining with a closed gate", |clients| {
        (!clients.iter().all(|client| {
            gate_active(client) == Some(true) && pads(client, 0.0) && client.snapshot().is_some()
        }))
        .then(|| [idle.clone(), idle.clone()])
    });
    assert_eq!(clients[1].player(), Some(players[1]));

    let mut contact_tick = None;
    drive_clients(&mut clients, "running against the closed gate", |clients| {
        let positions = [position(clients, 0), position(clients, 1)];
        for [_, y, z] in positions {
            assert!((0.5..0.65).contains(&y), "player left the arena floor");
            assert!(z > 0.4, "player passed through the closed gate at Z {z}");
        }
        let tick = clients[0].snapshot().unwrap().tick;
        if positions.iter().all(|position| position[2] < 0.85) {
            let first = *contact_tick.get_or_insert(tick);
            if tick >= first + 16 {
                return None;
            }
        }
        Some([forward.clone(), forward.clone()])
    });

    drive_clients(&mut clients, "returning to the switch row", |clients| {
        let inputs = [0, 1].map(|slot| GameInput {
            backward: position(clients, slot)[2] < 1.6,
            ..Default::default()
        });
        inputs.iter().any(|input| input.backward).then_some(inputs)
    });
    drive_clients(&mut clients, "teal switch alone", |clients| {
        (!clients.iter().all(|client| pads(client, 1.0))).then(|| {
            [
                GameInput {
                    left: position(clients, 0)[0] > -2.65,
                    ..Default::default()
                },
                idle.clone(),
            ]
        })
    });
    assert!(
        clients
            .iter()
            .all(|client| gate_active(client) == Some(true))
    );

    drive_clients(&mut clients, "opening the gate together", |clients| {
        (!clients
            .iter()
            .all(|client| gate_active(client) == Some(false) && pads(client, 2.0)))
        .then(|| {
            [
                idle.clone(),
                GameInput {
                    right: position(clients, 1)[0] < 2.65,
                    ..Default::default()
                },
            ]
        })
    });
    drive_clients(&mut clients, "teal exit alone", |clients| {
        if position(clients, 0)[2] <= -2.35 {
            return None;
        }
        // Center both players on their lanes before approaching the exits.
        let teal = position(clients, 0)[0] > -2.65;
        Some([
            GameInput {
                left: teal,
                forward: !teal,
                ..Default::default()
            },
            GameInput {
                right: position(clients, 1)[0] < 2.65,
                ..Default::default()
            },
        ])
    });
    assert!(
        clients
            .iter()
            .all(|client| client.snapshot().unwrap().outcome.is_none())
    );
    drive_clients(&mut clients, "winning together at the exits", |clients| {
        (!clients.iter().all(|client| {
            client.snapshot().unwrap().outcome.as_deref() == Some("success")
                && client.hud_values().and_then(|hud| hud.get("stage"))
                    == Some(&ScriptValue::Text("Relay complete".into()))
        }))
        .then(|| {
            [
                idle.clone(),
                GameInput {
                    forward: position(clients, 1)[2] > -2.35,
                    ..Default::default()
                },
            ]
        })
    });
}

#[test]
fn chaos_lab_reports_faults_rejoin_and_shared_victory() {
    let scene = example_scene().with_file_name("Co-op Coin Hunt.futty.scene.ron");
    let directory = tempfile::tempdir().unwrap();
    let report = directory.path().join("chaos.json");
    let run = Command::new(env!("CARGO_BIN_EXE_futty-mcp"))
        .arg("--chaos-lab")
        .arg(scene)
        .arg(&report)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(saved, serde_json::from_slice::<Value>(&run.stdout).unwrap());
    assert_eq!(saved["passed"], true);
    for check in ["shared_coin_once", "reconnect_kept_score", "both_won"] {
        assert_eq!(saved["checks"][check], true);
    }
    for fault in ["dropped", "delayed", "duplicated"] {
        assert!(saved["faults"][fault].as_u64().unwrap() > 0);
    }
}
