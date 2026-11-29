use std::{
    collections::BTreeMap,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use futty_core::Projection;
use futty_runtime::{
    CharacterAim, FIXED_STEP_SECONDS, GameInput, HealthState, HudKind, InputAction, Object,
    Runtime, Scene, SceneDimension, ScriptValue,
};
use glam::Vec3;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    Action, HeldActions, PLAY_ACTIONS, PlaySource,
    audio_stream::{AudioQueue, LOOP_LIMIT, NetworkAudioEvent},
    blind_fps::{Arena, arena_marker},
    game_client::{
        AnimationPlayback, AppliedInput, CompactPlayer, DuelResult, DuelShot, DuelSnapshot,
        ObjectSnapshot, PlayerSnapshot, SnapshotHealth, SpawnedPrefab, WorldHistory,
    },
    held_actions,
    hud_stream::HudHistory,
    replication_history::RevisionHistory,
    spawn_stream::SpawnHistory,
    step_input,
};

pub(super) const LEGACY_VERSION: u32 = 1;
pub(super) const VERSION: u32 = 2;
pub const DEFAULT_SERVER_PORT: u16 = 37920;
pub const MAX_NETWORK_PLAYERS: usize = 4;
pub(super) const MAX_PACKET: usize = 1200;
pub(super) const WORLD_PAGE_SIZE: usize = 4;
pub(super) const WORLD_LIMIT: usize = 16;
// Keep a full spawn roster within one datagram, including recovery after a lost revision.
pub(super) const SPAWN_LIMIT: usize = 4;
const INPUT_TICKS: u64 = 15;
const DUEL_FIRE_TICKS: u64 = 18;
const DUEL_DAMAGE: f32 = 25.0;
const DUEL_REACH: f32 = 40.0;
const IDLE_TICKS: u64 = 300;
const RESUME_TICKS: u64 = IDLE_TICKS + 30 * 60;
const NEUTRAL: HeldActions = [false; InputAction::ALL.len()];

#[derive(Deserialize, serde::Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Join {
        version: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        room_code: Option<Uuid>,
    },
    Resume {
        session_id: Uuid,
        attempt: u32,
        sequence: u32,
    },
    Input {
        session_id: Uuid,
        sequence: u32,
        actions: Vec<Action>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aim: Option<[f32; 2]>,
    },
    Snapshot {
        session_id: Uuid,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_revision: Option<u64>,
    },
    World {
        session_id: Uuid,
        page: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_revision: Option<u64>,
    },
    Spawns {
        session_id: Uuid,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_revision: Option<u64>,
    },
    Hud {
        session_id: Uuid,
        #[serde(skip_serializing_if = "Option::is_none")]
        after_revision: Option<u64>,
    },
    Audio {
        session_id: Uuid,
        next: u64,
    },
    Leave {
        session_id: Uuid,
    },
}

struct Peer {
    address: SocketAddr,
    session: Uuid,
    version: u32,
    resume_attempt: u32,
    last_seen: u64,
    last_input: u64,
    sequence: Option<u32>,
    applied_input: Option<AppliedInput>,
    held: HeldActions,
    prior: HeldActions,
    aim: Option<CharacterAim>,
    audio: AudioQueue,
}

impl Peer {
    fn new(address: SocketAddr, tick: u64, version: u32, audio: AudioQueue) -> Self {
        Self {
            address,
            session: Uuid::new_v4(),
            version,
            resume_attempt: 0,
            last_seen: tick,
            last_input: tick,
            sequence: None,
            applied_input: None,
            held: NEUTRAL,
            prior: NEUTRAL,
            aim: None,
            audio,
        }
    }

    fn connected(&self, tick: u64) -> bool {
        tick - self.last_seen < IDLE_TICKS
    }

    fn expired(&self, tick: u64) -> bool {
        let timeout = if self.version == VERSION {
            RESUME_TICKS
        } else {
            IDLE_TICKS
        };
        tick - self.last_seen >= timeout
    }
}

struct TrackedObject {
    id: Uuid,
    range: Option<u16>,
}

struct Game {
    runtime: Runtime,
    dimension: SceneDimension,
    players: Vec<Uuid>,
    player_history: RevisionHistory<Vec<PlayerSnapshot>>,
    first_person: bool,
    duel: Option<DuelSnapshot>,
    arena: Option<Arena>,
    tracked: Vec<TrackedObject>,
    world_history: Vec<Vec<WorldHistory>>,
    spawn_sync: bool,
    spawn_ranges: BTreeMap<Uuid, u16>,
    spawn_history: Vec<SpawnHistory>,
    hud_bindings: Vec<String>,
    hud_history: HudHistory,
    audio_sync: bool,
    audio_loops: BTreeMap<Uuid, NetworkAudioEvent>,
    peers: Vec<Option<Peer>>,
    tick: u64,
    requested_scene: Option<String>,
    room_code: Option<Uuid>,
}

impl Game {
    fn enable_public_queue(&mut self) -> Result<(), &'static str> {
        if self.arena.is_none() {
            return Err("Public matchmaking requires a Blind FPS arena");
        }
        self.room_code = None;
        Ok(())
    }

    fn load(path: &Path, room_code: Option<Uuid>) -> Result<Self, Box<dyn std::error::Error>> {
        let source = PlaySource::load(path).map_err(|error| error.message.to_string())?;
        Self::from_source(source, room_code)
    }

    fn from_source(
        PlaySource { scene, scripts, .. }: PlaySource,
        room_code: Option<Uuid>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let slots = network_players(&scene)?;
        let first_person = network_first_person(&scene, &slots);
        let characters = || slots.iter().map(|&index| &scene.entities[index]);
        let duelist =
            |object: &futty_runtime::Object| object.tags.iter().any(|tag| tag == "network_duel");
        let duel = if characters().any(duelist) {
            if !first_person
                || slots.len() != 2
                || !characters().all(|player| duelist(player) && player.health.is_some())
            {
                return Err("A network duel requires two first-person characters with health and the network_duel tag".into());
            }
            Some(DuelSnapshot::default())
        } else {
            None
        };
        let arena = if let Some(marker) = arena_marker(&scene) {
            if duel.is_some()
                || !first_person
                || !matches!(slots.len(), 2 | 4)
                || characters().any(|p| p.health.is_none())
            {
                return Err(
                    "Blind FPS requires two or four first-person network players with health"
                        .into(),
                );
            }
            let arena = Arena::new(&scene, &slots, marker);
            if arena.training && room_code.is_some() {
                return Err("Blind FPS training is local only".into());
            }
            Some(arena)
        } else {
            None
        };
        let tracked: Vec<_> = network_object_ranges(&scene)?
            .into_iter()
            .map(|(index, range)| TrackedObject {
                id: scene.entities[index].uuid,
                range,
            })
            .collect();
        let world_history = tracked
            .chunks(WORLD_PAGE_SIZE)
            .map(|objects| {
                // Unscoped pages can share one baseline for all players.
                let views = if objects.iter().any(|object| object.range.is_some()) {
                    slots.len()
                } else {
                    1
                };
                (0..views).map(|_| WorldHistory::default()).collect()
            })
            .collect();
        let mut spawn_ranges = BTreeMap::new();
        for (&id, prefab) in &scene.prefabs {
            let Some(root) = prefab.entities.first() else {
                continue;
            };
            if let Some(range) = network_range(root, "network_spawn_range_")
                .map_err(|error| format!("Prefab {}: {error}", prefab.name))?
            {
                if !prefab.sync_network_spawn() {
                    return Err(format!(
                        "Prefab {}: network_spawn_range_ requires network_sync on the root",
                        prefab.name
                    )
                    .into());
                }
                spawn_ranges.insert(id, range);
            }
        }
        let spawn_views = if spawn_ranges.is_empty() {
            1
        } else {
            slots.len()
        };
        let mut runtime = Runtime::new(&scene)?;
        let spawn_sync = scene
            .prefabs
            .values()
            .any(|prefab| prefab.sync_network_spawn());
        if spawn_sync {
            runtime.limit_network_spawns(SPAWN_LIMIT);
        }
        let audio_sync = scene
            .referenced_objects()
            .any(|object| object.audio_source.is_some());
        // Each client retains its local one-shot On Play cue. Looping sources use server state.
        let audio_loops = runtime
            .drain_audio()
            .filter(|cue| cue.source.looping)
            .take(LOOP_LIMIT)
            .map(|cue| (cue.object, cue.into()))
            .collect();
        runtime.start_seeded_scripts(&scene, &scripts, 0);
        runtime.prepare_play();
        let requested_scene = runtime.take_scene_request();
        let mut game = Self {
            runtime,
            dimension: scene.dimension,
            players: characters().map(|object| object.uuid).collect(),
            player_history: RevisionHistory::default(),
            first_person,
            duel,
            arena,
            tracked,
            world_history,
            spawn_sync,
            spawn_ranges,
            spawn_history: (0..spawn_views).map(|_| SpawnHistory::default()).collect(),
            hud_bindings: network_hud_bindings(&scene),
            hud_history: HudHistory::default(),
            audio_sync,
            audio_loops,
            peers: slots.iter().map(|_| None).collect(),
            tick: 0,
            requested_scene,
            room_code,
        };
        game.collect_audio();
        Ok(game)
    }

    fn advance(&mut self) {
        self.tick += 1;
        let mut expired = false;
        for slot in &mut self.peers {
            if slot.as_ref().is_some_and(|peer| peer.expired(self.tick)) {
                *slot = None;
                expired = true;
            }
        }
        if expired && let Some(arena) = &mut self.arena {
            arena.reset(&mut self.runtime);
        }
        if self.finished() {
            return;
        }
        let inputs: [GameInput; MAX_NETWORK_PLAYERS] = std::array::from_fn(|slot| {
            if let Some(peer) = self.peers.get_mut(slot).and_then(Option::as_mut)
                && peer.connected(self.tick)
            {
                if let Some(sequence) = peer.sequence
                    && peer
                        .applied_input
                        .is_none_or(|applied| applied.sequence != sequence)
                {
                    peer.applied_input = Some(AppliedInput {
                        sequence,
                        since_tick: self.tick,
                    });
                }
                let held = if self.tick - peer.last_input <= INPUT_TICKS {
                    peer.held
                } else {
                    NEUTRAL
                };
                let input = step_input(held, peer.prior, true);
                peer.prior = held;
                if let Some(aim) = peer.aim.take() {
                    self.runtime.set_character_aim(self.players[slot], aim);
                }
                input
            } else {
                Default::default()
            }
        });
        self.advance_duel([&inputs[0], &inputs[1]]);
        self.runtime.game_input(GameInput::default());
        let connected = std::array::from_fn(|slot| {
            self.peers
                .get(slot)
                .and_then(Option::as_ref)
                .is_some_and(|peer| peer.connected(self.tick))
        });
        for (slot, (&id, input)) in self.players.iter().zip(inputs.iter().cloned()).enumerate() {
            let movement = if self
                .arena
                .as_ref()
                .is_none_or(|arena| arena.can_move(slot, &connected))
            {
                input
            } else {
                GameInput::default()
            };
            self.runtime.game_input_for(id, movement);
        }
        self.runtime.tick(FIXED_STEP_SECONDS);
        if let Some(arena) = &mut self.arena {
            arena.advance(self.tick, &mut self.runtime, &inputs, connected);
        }
        self.collect_audio();
        self.requested_scene = self.runtime.take_scene_request();
    }

    fn collect_audio(&mut self) {
        let stopped = self.runtime.drain_stopped_audio().collect::<Vec<_>>();
        let cues = self.runtime.drain_audio().collect::<Vec<_>>();
        for event in stopped
            .into_iter()
            .map(|object| NetworkAudioEvent::Stop { object })
            .chain(cues.into_iter().map(NetworkAudioEvent::from))
        {
            match event {
                NetworkAudioEvent::Stop { object } => {
                    self.audio_loops.remove(&object);
                }
                NetworkAudioEvent::Play {
                    object,
                    looping: true,
                    ..
                } => {
                    if self.audio_loops.len() >= LOOP_LIMIT
                        && !self.audio_loops.contains_key(&object)
                    {
                        continue;
                    }
                    self.audio_loops.insert(object, event);
                }
                _ => {}
            }
            for peer in self.peers.iter_mut().flatten() {
                peer.audio
                    .publish(event, self.audio_loops.values().copied());
            }
        }
    }

    fn advance_duel(&mut self, inputs: [&GameInput; 2]) {
        let Some(duel) = &mut self.duel else { return };
        if self
            .peers
            .iter()
            .any(|peer| peer.as_ref().is_none_or(|peer| !peer.connected(self.tick)))
        {
            return;
        }
        let health = |player| {
            self.runtime
                .health_state(player)
                .is_some_and(HealthState::alive)
        };
        let duelists = [self.players[0], self.players[1]];
        let both_alive = duelists.into_iter().all(health);
        if both_alive {
            // Resolve both shots against the same poses and health before applying damage.
            let hits = [0, 1].map(|slot| {
                if !inputs[slot].action(InputAction::Fire).held
                    || duel.shots[slot].is_some_and(|shot| self.tick - shot.tick < DUEL_FIRE_TICKS)
                {
                    return false;
                }
                let hit = self.runtime.character_shot_hits(
                    self.players[slot],
                    self.players[1 - slot],
                    DUEL_REACH,
                );
                duel.shots[slot] = Some(DuelShot {
                    tick: self.tick,
                    hit,
                });
                hit
            });
            for (slot, hit) in hits.into_iter().enumerate() {
                if hit {
                    self.runtime
                        .damage(self.players[1 - slot], self.players[slot], DUEL_DAMAGE);
                }
            }
        }
        duel.result = match duelists.map(|id| {
            self.runtime
                .health_state(id)
                .is_some_and(HealthState::alive)
        }) {
            [true, true] => None,
            [true, false] => Some(DuelResult::Winner(self.players[0])),
            [false, true] => Some(DuelResult::Winner(self.players[1])),
            [false, false] => Some(DuelResult::Draw),
        };
    }

    fn finished(&self) -> bool {
        self.requested_scene.is_some()
            || self.runtime.game_outcome().is_some()
            || self.duel.as_ref().is_some_and(|duel| duel.result.is_some())
    }

    fn peer_index(&self, address: SocketAddr, session: Uuid) -> Option<usize> {
        self.peers.iter().position(|peer| {
            peer.as_ref()
                .is_some_and(|peer| peer.address == address && peer.session == session)
        })
    }

    fn peer(
        &mut self,
        address: SocketAddr,
        session: Uuid,
    ) -> Result<(usize, &mut Peer), &'static str> {
        let slot = self.peer_index(address, session).ok_or("unknown_session")?;
        let peer = self.peers[slot].as_mut().expect("matched session");
        if !peer.connected(self.tick) {
            return Err("unknown_session");
        }
        peer.last_seen = self.tick;
        Ok((slot, peer))
    }

    fn snapshot(&self, viewer: Uuid) -> Value {
        self.full_snapshot(
            viewer,
            &Self::player_states(
                &self.runtime,
                &self.players,
                &self.peers,
                self.tick,
                self.requested_scene.is_none(),
            ),
        )
    }

    fn player_states(
        runtime: &Runtime,
        players: &[Uuid],
        peers: &[Option<Peer>],
        tick: u64,
        in_scene: bool,
    ) -> Vec<PlayerSnapshot> {
        // Leave room for a full scene ID in terminal snapshots with four players.
        let includes_visual_state = players.len() <= 2 || in_scene;
        players
            .iter()
            .zip(peers)
            .map(|(&id, peer)| {
                let pose = runtime.object_pose(id);
                PlayerSnapshot {
                    id,
                    connected: peer.as_ref().is_some_and(|peer| peer.connected(tick)),
                    position: pose.map(|pose| pose.translation.to_array()),
                    rotation: pose.map(|pose| pose.rotation.to_array()),
                    health: includes_visual_state
                        .then(|| runtime.health_state(id))
                        .flatten()
                        .map(|health| SnapshotHealth {
                            current: health.current,
                            max: health.max,
                        }),
                    applied_input: None,
                    active: Some(pose.is_some() && runtime.is_active(id)),
                    animation: includes_visual_state
                        .then(|| Self::animation_playback(runtime, id))
                        .flatten(),
                }
            })
            .collect()
    }

    fn snapshot_acks(&self, viewer: Uuid) -> impl Iterator<Item = Option<AppliedInput>> + '_ {
        let finished = self.finished();
        let compact = self.players.len() > 2;
        self.players
            .iter()
            .zip(&self.peers)
            .map(move |(&id, peer)| {
                peer.as_ref()
                    .filter(|peer| {
                        peer.connected(self.tick) && !finished && (!compact || id == viewer)
                    })
                    .and_then(|peer| peer.applied_input)
            })
    }

    fn full_snapshot(&self, viewer: Uuid, states: &[PlayerSnapshot]) -> Value {
        let players: Vec<_> = states
            .iter()
            .copied()
            .zip(self.snapshot_acks(viewer))
            .enumerate()
            .map(|(slot, (mut player, ack))| {
                player.applied_input = ack;
                if let Some(arena) = &self.arena {
                    let viewer_slot = self
                        .players
                        .iter()
                        .position(|&id| id == viewer)
                        .unwrap_or(slot);
                    if slot != viewer_slot {
                        player.health = None;
                        if arena.training && slot > 0 {
                            player.connected = true;
                        }
                        if !arena.visible(viewer_slot, slot, self.tick) {
                            player.position = None;
                            player.rotation = None;
                        }
                    }
                    json!(CompactPlayer::from(player))
                } else if self.players.len() > 2 {
                    json!(CompactPlayer::from(player))
                } else {
                    let mut state = json!(player);
                    state["sequence"] = json!(
                        self.peers[slot]
                            .as_ref()
                            .filter(|peer| peer.connected(self.tick))
                            .and_then(|peer| peer.sequence)
                    );
                    state
                }
            })
            .collect();
        self.snapshot_frame(viewer, players)
    }

    fn revision_snapshot(&mut self, viewer: Uuid, after: Option<u64>) -> Value {
        self.player_history.refresh(self.tick, || {
            Self::player_states(
                &self.runtime,
                &self.players,
                &self.peers,
                self.tick,
                self.requested_scene.is_none(),
            )
        });
        let (_, revision, latest) = self.player_history.latest();
        if self.arena.is_some() {
            let mut packet = self.full_snapshot(viewer, latest);
            packet["revision"] = json!(revision);
            return packet;
        }
        if let Some(base) = after
            && let Some(old) = self.player_history.at(base)
        {
            let changed: Vec<_> = latest
                .iter()
                .enumerate()
                .filter(|&(slot, player)| old.get(slot) != Some(player))
                .map(|(_, player)| CompactPlayer::from(*player))
                .collect();
            if changed.len() < latest.len() {
                let mut packet = self.snapshot_frame(viewer, changed);
                packet["base"] = json!(base);
                packet["revision"] = json!(revision);
                let acks: Vec<_> = self
                    .snapshot_acks(viewer)
                    .map(|ack| ack.map(|ack| (ack.sequence, ack.since_tick)))
                    .collect();
                if acks.iter().any(Option::is_some) {
                    packet["acks"] = json!(acks);
                }
                return packet;
            }
        }
        let mut packet = self.full_snapshot(viewer, latest);
        packet["revision"] = json!(revision);
        packet
    }

    fn snapshot_frame(&self, viewer: Uuid, players: impl serde::Serialize) -> Value {
        let mut snapshot = json!({
            "tick": self.tick,
            "players": players,
            "world_objects": self.tracked.len(),
            "spawn_sync": self.spawn_sync,
            "hud_sync": !self.hud_bindings.is_empty(),
            "outcome": self.runtime.game_outcome(),
            "requested_scene": self.requested_scene,
        });
        if let Some(duel) = &self.duel {
            snapshot["duel"] = json!(duel);
        }
        if let Some(arena) = &self.arena
            && let Some(slot) = self.players.iter().position(|&id| id == viewer)
        {
            snapshot["arena"] = json!(arena.snapshot(slot, self.tick));
        }
        if !self.finished()
            && let Some((focus, _)) = self.runtime.interaction_focus(viewer)
        {
            snapshot["focus"] = json!(focus);
        }
        snapshot
    }

    fn animation_playback(runtime: &Runtime, id: Uuid) -> Option<AnimationPlayback> {
        let (animation, seconds) = runtime.object_animation(id)?;
        let clip = u8::try_from(animation.clip).ok()?;
        // shortcut: A clip clock saturates after 49 days. Widen the clock for long-lived rooms.
        let elapsed_ms = (seconds * 1000.0).round() as u32;
        Some((clip, elapsed_ms, animation.looping))
    }

    fn handle(&mut self, address: SocketAddr, request: Request) -> Result<Value, &'static str> {
        match request {
            Request::Join { version, room_code } => {
                if !matches!(version, LEGACY_VERSION | VERSION) {
                    return Err("unsupported_version");
                }
                if let Some(required) = self.room_code
                    && room_code != Some(required)
                {
                    return Err("invalid_room_code");
                }
                let seat_count = if self.arena.as_ref().is_some_and(|arena| arena.training) {
                    1
                } else {
                    self.peers.len()
                };
                let seats = &mut self.peers[..seat_count];
                let index = seats
                    .iter()
                    .position(|slot| slot.as_ref().is_some_and(|peer| peer.address == address))
                    .or_else(|| seats.iter().position(Option::is_none))
                    .ok_or("room_full")?;
                let peer = self.peers[index].get_or_insert_with(|| {
                    Peer::new(
                        address,
                        self.tick,
                        version,
                        AudioQueue::joining(self.audio_loops.values().copied()),
                    )
                });
                if !peer.connected(self.tick) {
                    return Err("resume_required");
                }
                peer.last_seen = self.tick;
                let session = peer.session;
                let version = peer.version;
                let mut response = json!({"version":version,"session_id":session,"player_id":self.players[index],"snapshot":self.snapshot(self.players[index])});
                if self.audio_sync {
                    response["audio_sync"] = json!(true);
                }
                Ok(response)
            }
            Request::Resume {
                session_id,
                attempt,
                sequence,
            } => {
                let Some(slot) = self.peer_index(address, session_id) else {
                    return Ok(json!({"session_id":session_id,"resume_failed":attempt}));
                };
                let peer = self.peers[slot].as_mut().expect("matched session");
                if peer.version != VERSION || attempt == 0 || attempt < peer.resume_attempt {
                    return Ok(json!({"session_id":session_id,"resume_failed":attempt}));
                }
                peer.last_seen = self.tick;
                if attempt > peer.resume_attempt {
                    peer.resume_attempt = attempt;
                    peer.held = NEUTRAL;
                    peer.prior = NEUTRAL;
                    peer.aim = None;
                    peer.sequence = Some(peer.sequence.map_or(sequence, |old| old.max(sequence)));
                    peer.applied_input = None;
                    peer.audio.resync(self.audio_loops.values().copied());
                }
                Ok(json!({"session_id":session_id,"resumed":{
                    "attempt":attempt,"tick":self.tick,"audio_start":peer.audio.start(),
                }}))
            }
            Request::Input {
                session_id,
                sequence,
                actions,
                aim,
            } => {
                if self.finished() {
                    return Err("match_finished");
                }
                if actions.len() > PLAY_ACTIONS.len() {
                    return Err("too_many_actions");
                }
                let aim = match aim {
                    Some(_) if !self.first_person => return Err("aim_unavailable"),
                    Some(angles) => Some(CharacterAim::from_degrees(angles).ok_or("invalid_aim")?),
                    None => None,
                };
                let tick = self.tick;
                let (_, peer) = self.peer(address, session_id)?;
                if peer.sequence.is_some_and(|previous| sequence <= previous) {
                    return Err("stale_input");
                }
                peer.sequence = Some(sequence);
                peer.last_input = tick;
                peer.held = held_actions(&actions);
                peer.aim = aim;
                Ok(json!({"accepted_sequence":sequence, "applies_at_tick":tick + 1}))
            }
            Request::Snapshot {
                session_id,
                after_revision,
            } => {
                let (slot, peer) = self.peer(address, session_id)?;
                let revisions = peer.version == VERSION;
                let viewer = self.players[slot];
                let snapshot = if revisions {
                    self.revision_snapshot(viewer, after_revision)
                } else {
                    self.snapshot(viewer)
                };
                Ok(json!({"snapshot":snapshot}))
            }
            Request::World {
                session_id,
                page,
                after_revision,
            } => {
                let (viewer, peer) = self.peer(address, session_id)?;
                let revisions = peer.version == VERSION;
                let views = self
                    .world_history
                    .get_mut(usize::from(page))
                    .ok_or("unknown_world_page")?;
                let scoped = views.len() > 1;
                let history = &mut views[if scoped { viewer } else { 0 }];
                let start = usize::from(page) * WORLD_PAGE_SIZE;
                history.refresh(self.tick, || {
                    let origin = scoped
                        .then(|| self.runtime.object_world_position(self.players[viewer]))
                        .flatten();
                    self.tracked[start..]
                        .iter()
                        .take(WORLD_PAGE_SIZE)
                        .map(|&TrackedObject { id, range }| {
                            if let Some(range) = range
                                && !self
                                    .runtime
                                    .object_world_position(id)
                                    .is_some_and(|position| {
                                        in_network_range(self.dimension, origin, position, range)
                                    })
                            {
                                return ObjectSnapshot {
                                    id,
                                    active: false,
                                    position: None,
                                    rotation: None,
                                    animation: None,
                                    outside_interest: true,
                                };
                            }
                            let transform = self.runtime.object_pose(id);
                            ObjectSnapshot {
                                id,
                                active: transform.is_some() && self.runtime.is_active(id),
                                position: transform.map(|pose| pose.translation.to_array()),
                                rotation: transform.map(|pose| pose.rotation.to_array()),
                                animation: Self::animation_playback(&self.runtime, id),
                                outside_interest: false,
                            }
                        })
                        .collect()
                });
                Ok(json!({"world":history.world_packet(page, revisions, after_revision)}))
            }
            Request::Spawns {
                session_id,
                after_revision,
            } => {
                let (viewer, peer) = self.peer(address, session_id)?;
                let revisions = peer.version == VERSION;
                let scoped = !self.spawn_ranges.is_empty();
                let history = &mut self.spawn_history[if scoped { viewer } else { 0 }];
                history.refresh(self.tick, || {
                    let origin = scoped
                        .then(|| self.runtime.object_world_position(self.players[viewer]))
                        .flatten();
                    self.runtime
                        .network_spawns()
                        .iter()
                        .filter_map(|(&id, &prefab)| {
                            let pose = self.runtime.object_pose(id)?;
                            if let Some(&range) = self.spawn_ranges.get(&prefab)
                                && !in_network_range(
                                    self.dimension,
                                    origin,
                                    pose.translation,
                                    range,
                                )
                            {
                                return None;
                            }
                            Some(SpawnedPrefab {
                                id,
                                prefab,
                                active: self.runtime.is_active(id),
                                position: pose.translation.to_array(),
                                rotation: pose.rotation.to_array(),
                            })
                        })
                        .collect()
                });
                Ok(json!({"spawns":history.spawn_packet(revisions, after_revision)}))
            }
            Request::Hud {
                session_id,
                after_revision,
            } => {
                let revisions = self.peer(address, session_id)?.1.version == VERSION;
                self.hud_history.refresh(self.tick, || {
                    self.hud_bindings
                        .iter()
                        .filter_map(|name| {
                            self.runtime
                                .hud_value(name)
                                .map(|value| (name.clone(), bound_hud_value(value)))
                        })
                        .collect()
                });
                Ok(self
                    .hud_history
                    .packet(revisions, after_revision)
                    .map_or_else(
                        || json!({"hud_unchanged":true}),
                        |packet| json!({"hud":packet}),
                    ))
            }
            Request::Audio { session_id, next } => {
                let (_, peer) = self.peer(address, session_id)?;
                Ok(json!({"audio":peer.audio.page(session_id, next)?}))
            }
            Request::Leave { session_id } => {
                let index = self
                    .peer_index(address, session_id)
                    .ok_or("unknown_session")?;
                self.peers[index] = None;
                if let Some(arena) = &mut self.arena {
                    arena.reset(&mut self.runtime);
                }
                Ok(json!({"left":true}))
            }
        }
    }
}

pub fn network_hud_bindings(scene: &Scene) -> Vec<String> {
    let mut bindings = Vec::new();
    for widget in &scene.hud {
        if matches!(widget.kind, HudKind::Text | HudKind::Gauge)
            && !widget.binding.is_empty()
            && !bindings.contains(&widget.binding)
        {
            bindings.push(widget.binding.clone());
            if bindings.len() == 8 {
                break;
            }
        }
    }
    bindings
}

fn bound_hud_value(value: ScriptValue) -> ScriptValue {
    let ScriptValue::Text(text) = value else {
        return value;
    };
    // Bound the JSON-encoded text and keep UTF-8 characters intact.
    let mut bytes = 0;
    ScriptValue::Text(
        text.chars()
            .map(|ch| if ch.is_control() { ' ' } else { ch })
            .take_while(|&ch| {
                bytes += if matches!(ch, '"' | '\\') {
                    2
                } else {
                    ch.len_utf8()
                };
                bytes <= 56
            })
            .collect(),
    )
}

pub(crate) fn validate_package(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let source = PlaySource::load(path).map_err(|error| error.message.to_string())?;
    let camera = source
        .scene
        .camera_index(None)
        .ok_or("Multiplayer view requires a camera")?;
    let needs_personal_view = source.scene.dimension == SceneDimension::ThreeD
        && source.scene.entities[camera].character.is_some();
    let game = Game::from_source(source, None)?;
    if needs_personal_view && !game.first_person {
        return Err("Assign perspective cameras to both players or use a shared camera".into());
    }
    Ok(())
}

pub fn network_players(scene: &Scene) -> Result<Vec<usize>, &'static str> {
    if scene.training_range.is_some() {
        return Err("Network multiplayer requires a standard scene");
    }
    let mut players: Vec<_> = scene
        .entities
        .iter()
        .enumerate()
        .filter_map(|(index, object)| {
            object
                .tags
                .iter()
                .any(|tag| tag == "network_player")
                .then_some(index)
        })
        .collect();
    if players.is_empty() {
        let first = scene
            .player_index()
            .ok_or("Scene needs two character controllers")?;
        let second = scene
            .local_player_two()
            .ok_or("Enable local co-op and add a second character")?;
        players.extend([first, second]);
    }
    if !(2..=MAX_NETWORK_PLAYERS).contains(&players.len()) {
        return Err("Tag two to four network_player objects");
    }
    if players.len() > 2 && scene.dimension != SceneDimension::TwoD && arena_marker(scene).is_none()
    {
        return Err("Three or four network players require a 2D scene");
    }
    if players.iter().any(|&index| {
        let object = &scene.entities[index];
        object.parent.is_some() || object.character.is_none()
    }) {
        return Err("Multiplayer player objects must be scene roots with character controllers");
    }
    Ok(players)
}

pub fn network_first_person(scene: &Scene, players: impl AsRef<[usize]>) -> bool {
    scene.dimension == SceneDimension::ThreeD
        && players.as_ref().iter().all(|&index| {
            let player = &scene.entities[index];
            player.parent.is_none()
                && player
                    .character
                    .is_some_and(|controller| controller.mode.is_spatial())
                && player
                    .camera
                    .is_some_and(|lens| lens.projection == Projection::Perspective)
        })
}

pub fn network_objects(scene: &Scene) -> Result<Vec<usize>, &'static str> {
    Ok(network_object_ranges(scene)?
        .into_iter()
        .map(|(index, _)| index)
        .collect())
}

fn in_network_range(
    dimension: SceneDimension,
    origin: Option<Vec3>,
    position: Vec3,
    range: u16,
) -> bool {
    origin.is_some_and(|origin| {
        let mut displacement = position - origin;
        if dimension == SceneDimension::TwoD {
            displacement.z = 0.0;
        }
        displacement.length_squared() <= f32::from(range).powi(2)
    })
}

fn network_range(object: &Object, prefix: &str) -> Result<Option<u16>, &'static str> {
    let mut ranges = object
        .tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(prefix));
    let Some(range) = ranges.next() else {
        return Ok(None);
    };
    if ranges.next().is_some() {
        return Err("Use at most one tag for each network range");
    }
    range
        .parse::<u16>()
        .ok()
        .filter(|range| (1..=1000).contains(range))
        .map(Some)
        .ok_or("Use a network range from 1 to 1000 world units")
}

/// Returns tracked scene indices and their optional per-player ranges in world units.
pub fn network_object_ranges(scene: &Scene) -> Result<Vec<(usize, Option<u16>)>, &'static str> {
    let mut tracked = Vec::new();
    for (index, object) in scene.entities.iter().enumerate() {
        let range = network_range(object, "network_range_")?;
        if !object.tags.iter().any(|tag| tag == "network_sync") {
            if range.is_some() {
                return Err("network_range_ requires the network_sync tag");
            }
            continue;
        }
        if object.character.is_some() || !object.has_renderer() {
            return Err("network_sync requires a renderable non-player object");
        }
        if range.is_some()
            && scene
                .entities
                .iter()
                .any(|child| child.parent == Some(object.uuid))
        {
            return Err("network_range_ requires an object without children");
        }
        if tracked.len() == WORLD_LIMIT {
            return Err("A network scene supports up to 16 network_sync objects");
        }
        tracked.push((index, range));
    }
    Ok(tracked)
}

/// Run a headless, authoritative multiplayer game on the IPv4 loopback interface.
pub fn serve(scene: &Path, port: u16) -> Result<(), Box<dyn std::error::Error>> {
    serve_at(scene, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port), None)
}

/// Run multiplayer on the selected private IPv4 interface.
pub fn serve_lan(scene: &Path, address: SocketAddrV4) -> Result<(), Box<dyn std::error::Error>> {
    if !address.ip().is_private() {
        return Err("Choose an explicit private LAN IPv4 address".into());
    }
    serve_at(scene, address, Some(Uuid::new_v4()))
}

pub struct TrainingServer {
    pub address: SocketAddrV4,
    stop: Option<mpsc::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl TrainingServer {
    pub fn start(scene: &Path) -> io::Result<Self> {
        let scene = scene.to_path_buf();
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        socket.set_nonblocking(true)?;
        let SocketAddr::V4(address) = socket.local_addr()? else {
            return Err(io::Error::other("Expected an IPv4 loopback socket"));
        };
        let (startup, ready) = mpsc::sync_channel(0);
        let (stop, running) = mpsc::channel::<()>();
        let worker = thread::Builder::new()
            .name("blind-fps-training".into())
            .spawn(move || {
                let game = Game::load(&scene, None)
                    .map_err(|error| error.to_string())
                    .and_then(|game| {
                        if game.arena.as_ref().is_some_and(|arena| arena.training) {
                            Ok(game)
                        } else {
                            Err("Expected a Blind FPS training scene".into())
                        }
                    });
                match game {
                    Ok(game) if startup.send(Ok(())).is_ok() => {
                        if let Err(error) = serve_game(game, socket, || {
                            matches!(running.try_recv(), Err(mpsc::TryRecvError::Empty))
                        }) {
                            eprintln!("Training stopped: {error}");
                        }
                    }
                    Err(error) => {
                        let _ = startup.send(Err(error));
                    }
                    Ok(_) => {}
                }
            })?;
        match ready.recv() {
            Ok(Ok(())) => Ok(Self {
                address,
                stop: Some(stop),
                worker: Some(worker),
            }),
            result => {
                let _ = worker.join();
                Err(io::Error::other(
                    result
                        .ok()
                        .and_then(Result::err)
                        .unwrap_or_else(|| "Training could not start".into()),
                ))
            }
        }
    }
}

impl Drop for TrainingServer {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve_at(
    scene: &Path,
    address: SocketAddrV4,
    room_code: Option<Uuid>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut game = Game::load(scene, room_code)?;
    let public =
        room_code.is_some() && std::env::var("FUTTY_PUBLIC_MATCHMAKING").as_deref() == Ok("1");
    if public {
        game.enable_public_queue()?;
    }
    let socket = UdpSocket::bind(address)?;
    socket.set_nonblocking(true)?;
    println!("{}", socket.local_addr()?);
    if let Some(room_code) = game.room_code {
        println!("Room code: {room_code}");
    } else if public {
        println!("Public matchmaking enabled");
    }
    io::stdout().flush()?;
    serve_game(game, socket, || true)
}

pub(crate) fn with_loopback_server<T>(
    scene: &Path,
    run: impl FnOnce(SocketAddrV4) -> Result<T, Box<dyn std::error::Error>>,
) -> Result<T, Box<dyn std::error::Error>> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    socket.set_nonblocking(true)?;
    let SocketAddr::V4(address) = socket.local_addr()? else {
        return Err("Expected an IPv4 loopback socket".into());
    };
    thread::scope(|scope| {
        let (ready, wait) = mpsc::sync_channel(0);
        let (stop, running) = mpsc::channel::<()>();
        let worker = scope.spawn(move || -> Result<(), String> {
            let game = Game::load(scene, None).map_err(|error| error.to_string())?;
            if ready.send(()).is_ok() {
                serve_game(game, socket, || {
                    matches!(running.try_recv(), Err(mpsc::TryRecvError::Empty))
                })
                .map_err(|error| error.to_string())?;
            }
            Ok(())
        });
        let result = wait
            .recv()
            .map_err(|error| error.into())
            .and_then(|()| run(address));
        drop(stop);
        worker
            .join()
            .map_err(|_| "The loopback test server stopped unexpectedly")??;
        result
    })
}

fn serve_game(
    mut game: Game,
    socket: UdpSocket,
    running: impl Fn() -> bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let period = Duration::from_secs_f64(f64::from(FIXED_STEP_SECONDS));
    let mut deadline = Instant::now() + period;
    let mut buffer = [0_u8; 65536];
    while running() {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        game.advance();
        for _ in 0..64 {
            let (size, address) = match socket.recv_from(&mut buffer) {
                Ok(packet) => packet,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => continue,
                Err(error) => return Err(error.into()),
            };
            if size > MAX_PACKET {
                continue;
            }
            let response = serde_json::from_slice(&buffer[..size])
                .map_err(|_| "invalid_request")
                .and_then(|request| game.handle(address, request))
                .unwrap_or_else(|error| json!({"error":error}));
            let payload = serde_json::to_vec(&response)?;
            // UDP loss is handled by the client polling again.
            if payload.len() <= MAX_PACKET {
                let _ = socket.send_to(&payload, address);
            }
        }
        deadline += period;
        if deadline <= Instant::now() {
            deadline = Instant::now() + period;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blind_fps_training_supports_one_player_from_tap_to_capture() {
        use super::super::blind_fps::CueKind;
        let scene = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/blind-fps/training.futty.scene.ron");
        assert!(validate_package(&scene).is_ok());
        assert!(Game::load(&scene, Some(Uuid::new_v4())).is_err());
        let mut game = Game::load(&scene, None).unwrap();
        let player = game.players[0];
        let target = game.players[1];
        let address = SocketAddr::from(([127, 0, 0, 1], 12000));
        let join = || Request::Join {
            version: VERSION,
            room_code: None,
        };
        let joined = game.handle(address, join()).unwrap();
        let session_id = serde_json::from_value(joined["session_id"].clone()).unwrap();
        assert_eq!(
            game.handle(SocketAddr::from(([127, 0, 0, 1], 12001)), join()),
            Err("room_full")
        );
        let mut sequence = 0;
        let mut advance = |game: &mut Game, actions: &[Action], ticks| {
            for i in 0..ticks {
                if i % 8 == 0 {
                    sequence += 1;
                    game.handle(
                        address,
                        Request::Input {
                            session_id,
                            sequence,
                            actions: actions.to_vec(),
                            aim: None,
                        },
                    )
                    .unwrap();
                }
                game.advance();
            }
        };
        advance(&mut game, &[Action::Interact], 1);
        let report = game.arena.as_ref().unwrap().snapshot(0, game.tick);
        assert!(report.ready && report.pulse.is_some());
        advance(&mut game, &[], 29);
        let report = game.arena.as_ref().unwrap().snapshot(0, game.tick);
        assert_ne!(report.visible & 2, 0);
        let frame = game.snapshot(player);
        assert_eq!(frame["players"][1]["f"].as_u64().unwrap() & 1, 1);
        assert!(frame["players"][1]["p"].is_array());
        assert!(report.cues.iter().any(|cue| cue.1 == CueKind::Echo));
        advance(&mut game, &[Action::Fire], 36);
        assert_eq!(game.runtime.health_state(target).unwrap().current, 0.0);
        advance(&mut game, &[Action::Reload], 80);
        assert_eq!(game.arena.as_ref().unwrap().snapshot(0, game.tick).ammo, 12);
        advance(&mut game, &[Action::Right], 58);
        assert_eq!(game.runtime.health_state(target).unwrap().current, 100.0);
        advance(&mut game, &[Action::Forward], 500);
        assert!((game.runtime.object_pose(player).unwrap().translation.z + 9.0).abs() < 4.2);
        advance(&mut game, &[], 500);
        let report = game.arena.as_ref().unwrap().snapshot(0, game.tick);
        assert_eq!(report.state.owner, Some(0));
        assert_eq!(report.state.winner, None);
        assert!(serde_json::to_vec(&game.snapshot(player)).unwrap().len() <= MAX_PACKET);
    }

    #[test]
    fn blind_fps_public_queue_is_opt_in_and_allows_join_without_code() {
        let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let code = Uuid::new_v4();
        let mut game = Game::load(
            &examples.join("blind-fps/station-1v1.futty.scene.ron"),
            Some(code),
        )
        .unwrap();
        let address = SocketAddr::from(([127, 0, 0, 1], 12345));
        let join = || Request::Join {
            version: VERSION,
            room_code: None,
        };
        assert_eq!(game.handle(address, join()), Err("invalid_room_code"));
        assert!(game.peers.iter().all(Option::is_none));
        game.enable_public_queue().unwrap();
        assert!(game.handle(address, join()).unwrap()["session_id"].is_string());
        let mut other = Game::load(
            &examples.join("local-multiplayer/Two Players.futty.scene.ron"),
            Some(code),
        )
        .unwrap();
        assert!(other.enable_public_queue().is_err());
        assert_eq!(other.handle(address, join()), Err("invalid_room_code"));
    }

    #[test]
    fn blind_fps_corner_returns_near_wall_before_far_wall() {
        use super::super::blind_fps::CueKind;
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/blind-fps/station-1v1.futty.scene.ron");
        let mut game = Game::load(&path, None).unwrap();
        let player = game.players[0];
        let mut pose = game.runtime.object_pose(player).unwrap();
        pose.translation = Vec3::new(21.5, 1.55, 24.0);
        assert!(game.runtime.respawn_character(player, pose));
        let mut inputs = std::array::from_fn(|_| GameInput::default());
        inputs[0].actions[InputAction::Interact as usize].pressed = true;
        let arena = game.arena.as_mut().unwrap();
        arena.advance(1, &mut game.runtime, &inputs, [true, true, false, false]);
        assert!(
            !arena
                .snapshot(0, 1)
                .cues
                .iter()
                .any(|cue| cue.1 == CueKind::Echo)
        );
        inputs[0] = GameInput::default();
        let mut echoes = Vec::new();
        for tick in 2..36 {
            arena.advance(tick, &mut game.runtime, &inputs, [true, true, false, false]);
            echoes.extend(
                arena
                    .snapshot(0, tick)
                    .cues
                    .into_iter()
                    .filter(|cue| cue.0 == tick && cue.1 == CueKind::Echo),
            );
        }
        assert!(echoes.len() >= 2, "{echoes:?}");
        assert!(echoes[0].0 < echoes[1].0);
        assert!(echoes[0].position().x > 22.5);
        assert!(echoes[1].position().z > 27.0);
    }

    #[test]
    fn blind_fps_resolves_cane_shots_and_respawn_with_four_slots() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/blind-fps");
        for map in ["station", "warehouse"] {
            let mut game = Game::load(&root.join(format!("{map}.futty.scene.ron")), None).unwrap();
            for slot in 0..4 {
                game.handle(
                    SocketAddr::from(([127, 0, 0, 1], 12000 + slot)),
                    Request::Join {
                        version: VERSION,
                        room_code: None,
                    },
                )
                .unwrap();
            }
            game.advance();
            assert!(
                game.snapshot(game.players[0])["arena"]["ready"]
                    .as_bool()
                    .unwrap()
            );
            let mut pose = game.runtime.object_pose(game.players[0]).unwrap();
            pose.translation = Vec3::new(1.0, 1.55, 2.8);
            assert!(game.runtime.respawn_character(game.players[0], pose));
            pose.translation.z = -2.8;
            assert!(game.runtime.respawn_character(game.players[1], pose));
            let mut input = GameInput::default();
            input.actions[InputAction::Interact as usize].pressed = true;
            let mut inputs: [GameInput; 4] = std::array::from_fn(|_| GameInput::default());
            inputs[0] = input;
            let arena = game.arena.as_mut().unwrap();
            arena.advance(2, &mut game.runtime, &inputs, [true; 4]);
            inputs[0] = GameInput::default();
            for tick in 3..44 {
                arena.advance(tick, &mut game.runtime, &inputs, [true; 4]);
            }
            let probe = arena.snapshot(0, 43);
            assert!(probe.visible & (1 << 1) != 0, "{map}");
            assert!(probe.state.contested, "{map}");
            assert!(
                arena
                    .snapshot(1, 10)
                    .cues
                    .iter()
                    .any(|cue| cue.1 == super::super::blind_fps::CueKind::Cane)
            );
            inputs[0].actions[InputAction::Fire as usize].held = true;
            for tick in 44..86 {
                arena.advance(tick, &mut game.runtime, &inputs, [true; 4]);
            }
            assert_eq!(
                game.runtime.health_state(game.players[1]).unwrap().current,
                0.0
            );
            inputs[0] = GameInput::default();
            arena.advance(400, &mut game.runtime, &inputs, [true; 4]);
            assert_eq!(
                game.runtime.health_state(game.players[1]).unwrap().current,
                100.0
            );
            let packet = json!({"snapshot":game.snapshot(game.players[0])});
            assert!(serde_json::to_vec(&packet).unwrap().len() <= MAX_PACKET);
        }
    }

    #[test]
    fn four_player_join_fits_one_datagram_with_full_precision_and_long_scene_ids() {
        let player_id = Uuid::new_v4();
        for transition in [None, Some("\"".repeat(128))] {
            let in_play = transition.is_none();
            let players = (0..MAX_NETWORK_PLAYERS)
                .map(|i| {
                    CompactPlayer::from(PlayerSnapshot {
                        id: player_id,
                        connected: true,
                        position: Some([f32::MIN; 3]),
                        rotation: Some([-f32::MIN_POSITIVE; 4]),
                        health: in_play.then_some(SnapshotHealth {
                            current: f32::MAX,
                            max: f32::MAX,
                        }),
                        active: Some(true),
                        applied_input: (in_play && i == 0).then_some(AppliedInput {
                            sequence: u32::MAX,
                            since_tick: u64::MAX,
                        }),
                        animation: in_play.then_some((u8::MAX, u32::MAX, false)),
                    })
                })
                .collect::<Vec<_>>();
            let mut snapshot = json!({
                "tick":u64::MAX, "players":players,"world_objects":WORLD_LIMIT,"spawn_sync":false,
                "hud_sync":false, "outcome":(!in_play).then_some("success"), "requested_scene":transition,
            });
            if in_play {
                snapshot["focus"] = json!(player_id);
            }
            let decoded: super::super::game_client::GameSnapshot =
                serde_json::from_value(snapshot.clone()).unwrap();
            assert_eq!(decoded.players[0].position, Some([f32::MIN; 3]));
            assert_eq!(decoded.players[0].rotation, Some([-f32::MIN_POSITIVE; 4]));
            let packet = json!({"version":VERSION,"session_id":player_id,"player_id":player_id,"snapshot":snapshot.clone(),"audio_sync":true});
            let bytes = serde_json::to_vec(&packet).unwrap();
            assert!(
                bytes.len() <= MAX_PACKET,
                "join response is {} bytes",
                bytes.len()
            );
            snapshot["revision"] = json!(u64::MAX);
            assert!(
                serde_json::to_vec(&json!({"snapshot":snapshot}))
                    .unwrap()
                    .len()
                    <= MAX_PACKET
            );
            snapshot["base"] = json!(u64::MAX - 1);
            snapshot["players"].as_array_mut().unwrap().remove(0);
            if in_play {
                snapshot["acks"] = json!([[u32::MAX, u64::MAX], null, null, null]);
            }
            assert!(
                serde_json::to_vec(&json!({"snapshot":snapshot}))
                    .unwrap()
                    .len()
                    <= MAX_PACKET
            );
        }
    }

    #[test]
    fn full_network_hud_fits_one_packet_with_long_bindings_and_escaped_text() {
        let text = "\\\"\n한".repeat(100);
        let values = (0..8)
            .map(|i| {
                (
                    format!("k{i}{}", "x".repeat(62)),
                    bound_hud_value(ScriptValue::Text(text.clone())),
                )
            })
            .collect();
        let mut history = HudHistory::default();
        history.refresh(u64::MAX - 1, Default::default);
        history.refresh(u64::MAX, || values);
        for after in [None, Some(1)] {
            let packet = json!({"hud":history.packet(true, after).unwrap()});
            assert!(serde_json::to_vec(&packet).unwrap().len() <= MAX_PACKET);
        }
    }

    #[test]
    fn animated_world_page_fits_in_one_datagram() {
        let long = -1.2345678e-38_f32;
        let position = [long; 3];
        let objects = (0..WORLD_PAGE_SIZE)
            .map(|_| ObjectSnapshot {
                id: Uuid::new_v4(),
                active: false,
                position: Some(position),
                rotation: Some([long, long, long, 0.99999994_f32]),
                animation: Some((u8::MAX, u32::MAX, false)),
                outside_interest: false,
            })
            .collect::<Vec<_>>();
        let mut before = objects.clone();
        for object in &mut before[1..] {
            object.animation = None;
        }
        let mut history = WorldHistory::default();
        history.refresh(u64::MAX - 1, || before);
        history.refresh(u64::MAX, || objects);
        for after in [None, Some(1)] {
            let packet = json!({"world":history.world_packet(u8::MAX, true, after)});
            let bytes = serde_json::to_vec(&packet).unwrap();
            assert!(
                bytes.len() <= MAX_PACKET,
                "animated page is {} bytes",
                bytes.len()
            );
        }
    }

    #[test]
    fn full_spawn_roster_fits_in_one_datagram_even_with_long_numbers() {
        let instances = (0..SPAWN_LIMIT)
            .map(|_| SpawnedPrefab {
                id: Uuid::new_v4(),
                prefab: Uuid::new_v4(),
                active: false,
                position: [f32::MIN; 3],
                rotation: [-f32::MIN_POSITIVE; 4],
            })
            .collect::<Vec<_>>();
        let mut before = instances.clone();
        for instance in &mut before[1..] {
            instance.id = Uuid::new_v4();
        }
        let mut history = SpawnHistory::default();
        history.refresh(u64::MAX - 1, || before);
        history.refresh(u64::MAX, || instances);
        for after in [None, Some(1)] {
            let packet = json!({"spawns":history.spawn_packet(true, after)});
            assert!(serde_json::to_vec(&packet).unwrap().len() <= MAX_PACKET);
        }
    }

    #[test]
    fn simultaneous_lethal_duel_shots_result_in_a_draw() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/local-multiplayer/Sightline Duel.futty.scene.ron");
        let mut scene = Scene::load(&example).unwrap();
        let slots = [
            scene.player_index().unwrap(),
            scene.local_player_two().unwrap(),
        ];
        for slot in slots {
            let player = &mut scene.entities[slot];
            player.transform.translation.x = 1.8;
            player.health.as_mut().unwrap().max = DUEL_DAMAGE;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Draw.futty.scene.ron");
        scene.save_new(&path).unwrap();
        let mut game = Game::load(&path, None).unwrap();
        for (slot, port) in game.peers.iter_mut().zip([12000, 12001]) {
            let mut peer = Peer::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                game.tick,
                VERSION,
                AudioQueue::default(),
            );
            peer.held[InputAction::Fire as usize] = true;
            *slot = Some(peer);
        }
        game.advance();
        let snapshot = game.snapshot(game.players[0]);
        assert_eq!(snapshot["duel"]["result"], "draw");
        for (slot, player) in game.players.iter().enumerate() {
            assert_eq!(snapshot["duel"]["shots"][slot]["hit"], true);
            assert_eq!(game.runtime.health_state(*player).unwrap().current, 0.0);
        }
    }

    #[test]
    fn timed_out_player_keeps_its_slot_and_resumes_without_replaying_old_input() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/local-multiplayer/Two Players.futty.scene.ron");
        let mut game = Game::load(&path, None).unwrap();
        let owner = "127.0.0.1:12000".parse().unwrap();
        let other = "127.0.0.1:12001".parse().unwrap();
        let visitor = "127.0.0.1:12002".parse().unwrap();
        let join = |version| Request::Join {
            version,
            room_code: None,
        };
        let admitted = game.handle(owner, join(VERSION)).unwrap();
        let session_id: Uuid = serde_json::from_value(admitted["session_id"].clone()).unwrap();
        game.tick = IDLE_TICKS - 1;
        game.handle(other, join(LEGACY_VERSION)).unwrap();
        game.advance();
        let position = game.snapshot(game.players[0])["players"][0]["position"].clone();
        assert_eq!(
            game.snapshot(game.players[0])["players"][0]["connected"],
            false
        );
        assert_eq!(game.handle(visitor, join(VERSION)), Err("room_full"));
        assert_eq!(game.handle(owner, join(VERSION)), Err("resume_required"));
        let input = |sequence| Request::Input {
            session_id,
            sequence,
            actions: vec![Action::Right],
            aim: None,
        };
        assert_eq!(game.handle(owner, input(3)), Err("unknown_session"));
        let resume = |attempt| Request::Resume {
            session_id,
            attempt,
            sequence: 7,
        };
        assert_eq!(game.handle(visitor, resume(1)).unwrap()["resume_failed"], 1);
        let accepted = game.handle(owner, resume(1)).unwrap();
        assert_eq!(accepted["resumed"]["attempt"], 1);
        assert_eq!(
            game.snapshot(game.players[0])["players"][0]["position"],
            position
        );
        assert_eq!(
            game.snapshot(game.players[0])["players"][0]["connected"],
            true
        );
        assert_eq!(game.handle(owner, input(7)), Err("stale_input"));
        assert!(game.handle(owner, input(8)).is_ok());
        assert_eq!(game.handle(owner, resume(1)).unwrap(), accepted);
        assert!(game.peers[0].as_ref().unwrap().held[InputAction::MoveRight as usize]);
        game.tick += RESUME_TICKS - 1;
        game.advance();
        assert_eq!(game.handle(owner, resume(2)).unwrap()["resume_failed"], 2);
        assert_eq!(
            game.handle(visitor, join(VERSION)).unwrap()["player_id"],
            admitted["player_id"]
        );
    }

    #[test]
    fn lan_join_requires_the_room_code_before_allocating_a_slot() {
        let example = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/local-multiplayer/Two Players.futty.scene.ron");
        let code = Uuid::new_v4();
        let mut game = Game::load(&example, Some(code)).unwrap();
        let address = "192.168.1.10:12345".parse().unwrap();
        let join = |game: &mut Game, room_code| {
            game.handle(
                address,
                Request::Join {
                    version: VERSION,
                    room_code,
                },
            )
        };
        assert_eq!(join(&mut game, None), Err("invalid_room_code"));
        assert_eq!(
            join(&mut game, Some(Uuid::new_v4())),
            Err("invalid_room_code")
        );
        assert!(game.peers.iter().all(Option::is_none));
        let accepted = join(&mut game, Some(code)).unwrap();
        assert!(accepted["session_id"].is_string());
        assert_eq!(
            join(&mut game, Some(code)).unwrap()["session_id"],
            accepted["session_id"]
        );
        assert_eq!(join(&mut game, None), Err("invalid_room_code"));
    }
}
