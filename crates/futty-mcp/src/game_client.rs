use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4, UdpSocket},
    time::{Duration, Instant},
};

use futty_runtime::{CharacterAim, GameInput, ScriptFields};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Action,
    audio_stream::{AudioPage, AudioReceiver, NetworkAudioEvent},
    hud_stream::HudState,
    local_server::{
        LEGACY_VERSION, MAX_NETWORK_PLAYERS, Request, VERSION, WORLD_LIMIT, WORLD_PAGE_SIZE,
    },
    replication_history::RevisionHistory,
    spawn_stream::SpawnState,
};

pub use super::spawn_stream::{SpawnSnapshot, SpawnedPrefab};

const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(5);
const RECONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const JOIN_INTERVAL: Duration = Duration::from_millis(250);

const INPUTS: [Action; 9] = [
    Action::Forward,
    Action::Backward,
    Action::Left,
    Action::Right,
    Action::Jump,
    Action::Interact,
    Action::Fire,
    Action::Reload,
    Action::Retry,
];

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct PlayerSnapshot {
    pub id: Uuid,
    pub connected: bool,
    pub position: Option<[f32; 3]>,
    pub rotation: Option<[f32; 4]>,
    pub health: Option<SnapshotHealth>,
    pub active: Option<bool>,
    pub applied_input: Option<AppliedInput>,
    #[serde(rename = "a", skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimationPlayback>,
}

// Fixed-width float bits keep four poses and the viewer's input acknowledgement
// within one datagram without reducing their precision.
#[derive(Deserialize, Serialize)]
pub(super) struct CompactPlayer {
    id: Uuid,
    #[serde(rename = "f")]
    flags: u8,
    #[serde(rename = "p", skip_serializing_if = "Option::is_none")]
    position: Option<[u32; 3]>,
    #[serde(rename = "q", skip_serializing_if = "Option::is_none")]
    rotation: Option<[u32; 4]>,
    #[serde(rename = "h", skip_serializing_if = "Option::is_none")]
    health: Option<[u32; 2]>,
    #[serde(rename = "k", skip_serializing_if = "Option::is_none")]
    ack: Option<(u32, u64)>,
    #[serde(rename = "a", skip_serializing_if = "Option::is_none")]
    animation: Option<AnimationPlayback>,
}

impl From<PlayerSnapshot> for CompactPlayer {
    fn from(player: PlayerSnapshot) -> Self {
        Self {
            id: player.id,
            flags: u8::from(player.connected) | (u8::from(player.active == Some(true)) << 1),
            position: player.position.map(|pose| pose.map(f32::to_bits)),
            rotation: player.rotation.map(|pose| pose.map(f32::to_bits)),
            health: player
                .health
                .map(|health| [health.current.to_bits(), health.max.to_bits()]),
            ack: player
                .applied_input
                .map(|ack| (ack.sequence, ack.since_tick)),
            animation: player.animation,
        }
    }
}

impl From<CompactPlayer> for PlayerSnapshot {
    fn from(player: CompactPlayer) -> Self {
        Self {
            id: player.id,
            connected: player.flags & 1 != 0,
            active: Some(player.flags & 2 != 0),
            position: player.position.map(|pose| pose.map(f32::from_bits)),
            rotation: player.rotation.map(|pose| pose.map(f32::from_bits)),
            health: player.health.map(|[current, max]| SnapshotHealth {
                current: f32::from_bits(current),
                max: f32::from_bits(max),
            }),
            applied_input: player.ack.map(|(sequence, since_tick)| AppliedInput {
                sequence,
                since_tick,
            }),
            animation: player.animation,
        }
    }
}

fn read_players<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<PlayerSnapshot>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum WirePlayer {
        Legacy(PlayerSnapshot),
        Compact(CompactPlayer),
    }
    let players = Vec::<WirePlayer>::deserialize(decoder)?;
    Ok(players
        .into_iter()
        .map(|player| match player {
            WirePlayer::Legacy(player) => player,
            WirePlayer::Compact(player) => player.into(),
        })
        .collect())
}

// Clip index, elapsed milliseconds, loop flag. Kept compact for four-object world pages.
pub type AnimationPlayback = (u8, u32, bool);

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct AppliedInput {
    pub sequence: u32,
    pub since_tick: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct SnapshotHealth {
    pub current: f32,
    pub max: f32,
}

#[derive(Deserialize)]
pub struct GameSnapshot {
    pub tick: u64,
    #[serde(deserialize_with = "read_players")]
    pub players: Vec<PlayerSnapshot>,
    pub focus: Option<Uuid>,
    pub outcome: Option<String>,
    pub requested_scene: Option<String>,
    #[serde(default)]
    pub duel: Option<DuelSnapshot>,
    #[serde(default)]
    pub arena: Option<super::blind_fps::ArenaSnapshot>,
    #[serde(default)]
    world_objects: usize,
    #[serde(default)]
    spawn_sync: bool,
    #[serde(default)]
    hud_sync: bool,
}

impl GameSnapshot {
    pub fn finished(&self) -> bool {
        self.requested_scene.is_some()
            || self.outcome.is_some()
            || self.duel.as_ref().is_some_and(|duel| duel.result.is_some())
            || self
                .arena
                .as_ref()
                .is_some_and(|arena| arena.state.winner.is_some())
    }
}

#[derive(Deserialize)]
struct SnapshotState {
    #[serde(flatten)]
    snapshot: GameSnapshot,
    revision: Option<u64>,
    base: Option<u64>,
    acks: Option<Vec<Option<(u32, u64)>>>,
}

impl SnapshotState {
    fn restore(
        mut self,
        previous: Option<&GameSnapshot>,
        previous_revision: Option<u64>,
        expected: &[Uuid],
    ) -> io::Result<Option<(GameSnapshot, Option<u64>)>> {
        const MISMATCH: &str = "The host is running a different scene";
        if let Some(base) = self.base {
            let Some(previous) = previous.filter(|_| previous_revision == Some(base)) else {
                return Ok(None);
            };
            if self.revision.is_none_or(|revision| {
                revision < base || (revision == base && !self.snapshot.players.is_empty())
            }) {
                return Ok(None);
            }
            self.snapshot.players =
                patch_roster(&previous.players, self.snapshot.players, |player| player.id)
                    .ok_or_else(|| io::Error::other(MISMATCH))?;
            if self
                .acks
                .as_ref()
                .is_some_and(|acks| acks.len() != expected.len())
            {
                return Ok(None);
            }
            for (slot, player) in self.snapshot.players.iter_mut().enumerate() {
                player.applied_input =
                    self.acks
                        .as_ref()
                        .and_then(|acks| acks[slot])
                        .map(|(sequence, since_tick)| AppliedInput {
                            sequence,
                            since_tick,
                        });
            }
        }
        if !self
            .snapshot
            .players
            .iter()
            .map(|player| player.id)
            .eq(expected.iter().copied())
        {
            return Err(io::Error::other(MISMATCH));
        }
        Ok(Some((self.snapshot, self.revision)))
    }
}

fn patch_roster<T: Copy>(base: &[T], changes: Vec<T>, id: impl Fn(&T) -> Uuid) -> Option<Vec<T>> {
    let mut changes = changes.into_iter().peekable();
    let merged = base
        .iter()
        .map(|old| {
            if changes.peek().is_some_and(|update| id(update) == id(old)) {
                changes.next().expect("matched update")
            } else {
                *old
            }
        })
        .collect();
    changes.next().is_none().then_some(merged)
}

#[derive(Default, Deserialize, Serialize)]
pub struct DuelSnapshot {
    pub shots: [Option<DuelShot>; 2],
    pub result: Option<DuelResult>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct DuelShot {
    pub tick: u64,
    pub hit: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DuelResult {
    Winner(Uuid),
    Draw,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct ObjectSnapshot {
    pub id: Uuid,
    pub active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<[f32; 4]>,
    #[serde(rename = "a", skip_serializing_if = "Option::is_none")]
    pub animation: Option<AnimationPlayback>,
    #[serde(rename = "o", default, skip_serializing_if = "std::ops::Not::not")]
    pub outside_interest: bool,
}

#[derive(Deserialize, Serialize)]
pub struct WorldPage {
    pub tick: u64,
    page: u8,
    pub objects: Vec<ObjectSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base: Option<u64>,
}

pub(super) type WorldHistory = RevisionHistory<Vec<ObjectSnapshot>>;

impl RevisionHistory<Vec<ObjectSnapshot>> {
    pub(super) fn world_packet(&self, page: u8, revisions: bool, after: Option<u64>) -> WorldPage {
        let (tick, revision, latest) = self.latest();
        let prior = after
            .filter(|_| revisions)
            .and_then(|base| self.at(base).map(|objects| (base, objects)));
        let objects: Vec<_> = latest
            .iter()
            .enumerate()
            .filter(|&(index, object)| prior.is_none_or(|(_, old)| old.get(index) != Some(object)))
            .map(|(_, object)| *object)
            .collect();
        let base = prior
            .filter(|_| objects.len() < latest.len())
            .map(|(base, _)| base);
        WorldPage {
            tick,
            page,
            objects,
            revision: revisions.then_some(revision),
            base,
        }
    }
}

impl WorldPage {
    fn apply(mut self, current: &mut Option<Self>, expected: &[Uuid]) -> io::Result<()> {
        const MISMATCH: &str = "The host's network objects differ from this scene";
        if current.as_ref().is_some_and(|old| self.tick <= old.tick) {
            return Ok(());
        }
        if let Some(base) = self.base {
            let Some(previous) = current.as_ref().filter(|old| old.revision == Some(base)) else {
                return Ok(());
            };
            if self.revision.is_none_or(|revision| {
                revision < base || (revision == base && !self.objects.is_empty())
            }) {
                return Ok(());
            }
            self.objects = patch_roster(&previous.objects, self.objects, |object| object.id)
                .ok_or_else(|| io::Error::other(MISMATCH))?;
            self.base = None;
        } else if !self
            .objects
            .iter()
            .map(|object| object.id)
            .eq(expected.iter().copied())
        {
            return Err(io::Error::other(MISMATCH));
        }
        *current = Some(self);
        Ok(())
    }
}

#[derive(Deserialize)]
struct Reply {
    version: Option<u32>,
    error: Option<String>,
    session_id: Option<Uuid>,
    player_id: Option<Uuid>,
    snapshot: Option<SnapshotState>,
    world: Option<WorldPage>,
    spawns: Option<SpawnState>,
    hud: Option<HudState>,
    audio_sync: Option<bool>,
    audio: Option<AudioPage>,
    resumed: Option<ResumeReply>,
    resume_failed: Option<u32>,
}

#[derive(Deserialize)]
struct ResumeReply {
    attempt: u32,
    tick: u64,
    audio_start: u64,
}

pub struct GameClient {
    socket: super::match_tcp::PacketSocket,
    room_code: Option<Uuid>,
    expected: Vec<Uuid>,
    session: Option<(Uuid, Uuid)>,
    version: u32,
    resume_attempt: u32,
    reconnect_until: Option<Instant>,
    minimum_tick: u64,
    snapshot: Option<GameSnapshot>,
    snapshot_revision: Option<u64>,
    expected_objects: Vec<Uuid>,
    world_pages: Vec<Option<WorldPage>>,
    track_spawns: bool,
    spawn_snapshot: Option<SpawnState>,
    hud_bindings: Vec<String>,
    hud_snapshot: Option<HudState>,
    audio_sync: bool,
    audio: Option<AudioReceiver>,
    last_snapshot: Instant,
    next_send: Instant,
    sequence: u32,
    pressed: [bool; INPUTS.len()],
}

impl GameClient {
    pub fn connect(
        address: SocketAddrV4,
        room_code: Option<Uuid>,
        players: impl AsRef<[Uuid]>,
    ) -> io::Result<Self> {
        if !address.ip().is_loopback() && !address.ip().is_private() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a localhost or private LAN IPv4 address",
            ));
        }
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        socket.connect(address)?;
        socket.set_nonblocking(true)?;
        Self::open(
            super::match_tcp::PacketSocket::Udp(socket),
            room_code,
            players.as_ref(),
        )
    }

    pub fn connect_tcp(
        address: SocketAddrV4,
        map: u8,
        room_code: Option<Uuid>,
        players: impl AsRef<[Uuid]>,
    ) -> io::Result<Self> {
        Self::open(
            super::match_tcp::PacketSocket::relay(address, map)?,
            room_code,
            players.as_ref(),
        )
    }

    fn open(
        socket: super::match_tcp::PacketSocket,
        room_code: Option<Uuid>,
        players: &[Uuid],
    ) -> io::Result<Self> {
        if !(2..=MAX_NETWORK_PLAYERS).contains(&players.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "A multiplayer scene needs two to four players",
            ));
        }
        let now = Instant::now();
        Ok(Self {
            socket,
            room_code,
            expected: players.to_vec(),
            session: None,
            version: VERSION,
            resume_attempt: 0,
            reconnect_until: None,
            minimum_tick: 0,
            snapshot: None,
            snapshot_revision: None,
            expected_objects: Vec::new(),
            world_pages: Vec::new(),
            track_spawns: false,
            spawn_snapshot: None,
            hud_bindings: Vec::new(),
            hud_snapshot: None,
            audio_sync: false,
            audio: None,
            last_snapshot: now,
            next_send: now,
            sequence: 0,
            pressed: [false; INPUTS.len()],
        })
    }

    pub fn snapshot(&self) -> Option<&GameSnapshot> {
        self.snapshot.as_ref()
    }

    pub fn is_reconnecting(&self) -> bool {
        self.reconnect_until.is_some()
    }

    pub fn track_world(&mut self, ids: Vec<Uuid>) -> io::Result<()> {
        if ids.len() > WORLD_LIMIT {
            return Err(io::Error::other("Too many network_sync objects"));
        }
        self.world_pages = (0..ids.len().div_ceil(WORLD_PAGE_SIZE))
            .map(|_| None)
            .collect();
        self.expected_objects = ids;
        Ok(())
    }

    pub fn world_pages(&self) -> impl Iterator<Item = &WorldPage> {
        self.world_pages.iter().flatten()
    }

    pub fn track_spawns(&mut self, enabled: bool) {
        self.track_spawns = enabled;
    }

    pub fn spawn_snapshot(&self) -> Option<&SpawnSnapshot> {
        self.spawn_snapshot.as_ref().map(|state| &state.snapshot)
    }

    pub fn track_hud(&mut self, bindings: Vec<String>) {
        self.hud_bindings = bindings;
        self.hud_snapshot = None;
    }

    pub fn track_audio(&mut self) {
        self.audio.get_or_insert_with(AudioReceiver::default);
    }

    pub fn syncs_audio(&self) -> bool {
        self.audio_sync
    }

    pub fn drain_audio_events(&mut self) -> impl Iterator<Item = NetworkAudioEvent> + '_ {
        self.audio
            .iter_mut()
            .flat_map(|audio| audio.pending.drain(..))
    }

    pub fn hud_values(&self) -> Option<&ScriptFields> {
        self.hud_snapshot.as_ref().map(|snapshot| &snapshot.values)
    }

    pub fn player(&self) -> Option<Uuid> {
        self.session.map(|(_, player_id)| player_id)
    }

    pub fn input_sequence(&self) -> u32 {
        self.sequence
    }

    pub fn poll(&mut self, input: Option<&GameInput>) -> io::Result<()> {
        self.poll_with_aim(input, None)
    }

    pub fn poll_with_aim(
        &mut self,
        input: Option<&GameInput>,
        aim: Option<CharacterAim>,
    ) -> io::Result<()> {
        let now = Instant::now();
        let mut bytes = [0; 1200];
        for _ in 0..32 {
            let size = match self.socket.recv(&mut bytes) {
                Ok(size) => size,
                Err(error) if transient(&error) => break,
                Err(error) => return Err(error),
            };
            let Ok(reply) = serde_json::from_slice::<Reply>(&bytes[..size]) else {
                continue;
            };
            if self.is_reconnecting() {
                if reply.session_id == self.session.map(|(session, _)| session) {
                    if reply.resume_failed == Some(self.resume_attempt) {
                        return Err(io::Error::other(
                            "Your place in the room could not be restored",
                        ));
                    }
                    if let Some(resumed) = reply.resumed
                        && resumed.attempt == self.resume_attempt
                    {
                        self.reconnect_until = None;
                        self.minimum_tick = resumed.tick;
                        self.last_snapshot = now;
                        self.next_send = now;
                        if let Some(audio) = &mut self.audio {
                            audio.next = resumed.audio_start;
                        }
                    }
                }
                continue;
            }
            if let Some(error) = reply.error {
                return Err(io::Error::other(
                    match error.as_str() {
                        "stale_input" | "match_finished" => continue,
                        "unknown_session" if self.version == VERSION && self.session.is_some() => {
                            continue;
                        }
                        "unsupported_version" if self.session.is_none() => {
                            self.version = LEGACY_VERSION;
                            self.next_send = now;
                            continue;
                        }
                        "room_full" => "The room is full",
                        "invalid_room_code" => "The host rejected the room code",
                        "unknown_session" => "The session expired. Reopen the game to join again",
                        "unsupported_version" => "The server uses a different protocol version",
                        _ => error.as_str(),
                    }
                    .to_owned(),
                ));
            }
            if let Some(spawns) = reply.spawns
                && self.session.is_some()
                && spawns.snapshot.tick >= self.minimum_tick
                && self.track_spawns
            {
                spawns.apply(&mut self.spawn_snapshot);
            }
            if let Some(hud) = reply.hud
                && self.session.is_some()
                && hud.tick >= self.minimum_tick
                && !self.hud_bindings.is_empty()
            {
                hud.apply(&mut self.hud_snapshot, &self.hud_bindings);
            }
            if let Some(page) = reply.audio
                && self.audio_sync
                && self
                    .session
                    .is_some_and(|session| page.session_id == session.0)
                && let Some(audio) = &mut self.audio
            {
                audio.accept(page);
            }
            if let Some(world) = reply.world
                && self.session.is_some()
                && world.tick >= self.minimum_tick
            {
                let page = usize::from(world.page);
                let Some(current) = self.world_pages.get_mut(page) else {
                    continue;
                };
                let start = page * WORLD_PAGE_SIZE;
                let expected = &self.expected_objects
                    [start..(start + WORLD_PAGE_SIZE).min(self.expected_objects.len())];
                world.apply(current, expected)?;
            }
            let Some(state) = reply.snapshot else {
                continue;
            };
            if state.snapshot.tick < self.minimum_tick
                || self
                    .snapshot
                    .as_ref()
                    .is_some_and(|old| state.snapshot.tick <= old.tick)
            {
                continue;
            }
            let Some((snapshot, revision)) = state.restore(
                self.snapshot.as_ref(),
                self.snapshot_revision,
                &self.expected,
            )?
            else {
                continue;
            };
            if self.session.is_none() {
                let Some(session) = reply.session_id.zip(reply.player_id) else {
                    continue;
                };
                self.session = Some(session);
                self.version = reply.version.unwrap_or(LEGACY_VERSION);
                self.audio_sync = reply.audio_sync.unwrap_or(false) && self.audio.is_some();
                self.next_send = now;
            }
            if self.player().is_none_or(|id| !self.expected.contains(&id))
                || snapshot.world_objects != self.expected_objects.len()
                || snapshot.spawn_sync != self.track_spawns
            {
                return Err(io::Error::other("The host is running a different scene"));
            }
            self.snapshot = Some(snapshot);
            self.snapshot_revision = revision;
            self.last_snapshot = now;
        }
        if !self.is_reconnecting() && now.duration_since(self.last_snapshot) >= SNAPSHOT_TIMEOUT {
            if self.session.is_none() || self.version != VERSION {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The server stopped responding",
                ));
            }
            self.resume_attempt += 1;
            self.reconnect_until = Some(now + RECONNECT_TIMEOUT);
            self.next_send = now;
            self.snapshot = None;
            self.snapshot_revision = None;
            self.world_pages.iter_mut().for_each(|page| *page = None);
            self.spawn_snapshot = None;
            self.hud_snapshot = None;
            self.pressed.fill(false);
            if let Some(audio) = &mut self.audio {
                audio.pending.clear();
            }
        }
        if let Some(deadline) = self.reconnect_until {
            if now >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Could not reconnect to the server",
                ));
            }
            if now >= self.next_send {
                let (session_id, _) = self.session.expect("reconnect retains the session");
                self.send(Request::Resume {
                    session_id,
                    attempt: self.resume_attempt,
                    sequence: self.sequence,
                })?;
                self.next_send = now + JOIN_INTERVAL;
            }
            return Ok(());
        }
        for (i, action) in INPUTS.into_iter().enumerate() {
            self.pressed[i] =
                input.is_some_and(|keys| self.pressed[i] || keys.action(action.input()).pressed);
        }
        if now < self.next_send {
            return Ok(());
        }
        if let Some((session_id, _)) = self.session {
            if self
                .snapshot
                .as_ref()
                .is_some_and(|state| !state.finished())
            {
                let actions = INPUTS
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, action)| {
                        (self.pressed[i]
                            || input.is_some_and(|keys| keys.action(action.input()).held))
                        .then_some(action)
                    })
                    .collect();
                self.sequence += 1;
                self.send(Request::Input {
                    session_id,
                    sequence: self.sequence,
                    actions,
                    aim: aim.map(CharacterAim::degrees),
                })?;
                self.pressed.fill(false);
            }
            self.send(Request::Snapshot {
                session_id,
                after_revision: self.snapshot_revision,
            })?;
            for (page, state) in self.world_pages.iter().enumerate() {
                self.send(Request::World {
                    session_id,
                    page: page as u8,
                    after_revision: state.as_ref().and_then(|state| state.revision),
                })?;
            }
            if self.track_spawns {
                self.send(Request::Spawns {
                    session_id,
                    after_revision: self
                        .spawn_snapshot
                        .as_ref()
                        .and_then(|state| state.revision),
                })?;
            }
            if !self.hud_bindings.is_empty()
                && self.snapshot.as_ref().is_some_and(|state| state.hud_sync)
            {
                self.send(Request::Hud {
                    session_id,
                    after_revision: self.hud_snapshot.as_ref().and_then(|state| state.revision),
                })?;
            }
            if self.audio_sync
                && let Some(audio) = &self.audio
            {
                self.send(Request::Audio {
                    session_id,
                    next: audio.next,
                })?;
            }
            self.next_send = now + Duration::from_millis(33);
        } else {
            self.send(Request::Join {
                version: self.version,
                room_code: self.room_code,
            })?;
            self.next_send = now + JOIN_INTERVAL;
        }
        Ok(())
    }

    fn send(&self, request: Request) -> io::Result<()> {
        let bytes = serde_json::to_vec(&request).map_err(io::Error::other)?;
        match self.socket.send(&bytes) {
            Ok(_) => Ok(()),
            Err(error) if transient(&error) => Ok(()),
            Err(error) => Err(error),
        }
    }
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NetworkDown
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
    )
}

impl Drop for GameClient {
    fn drop(&mut self) {
        if let Some((session_id, _)) = self.session {
            let _ = self.send(Request::Leave { session_id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::net::SocketAddr;

    #[test]
    fn player_delta_reconstructs_the_roster_and_refreshes_input_acknowledgements() {
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let players = ids.map(|id| PlayerSnapshot {
            id,
            connected: true,
            position: Some([0.0; 3]),
            rotation: None,
            health: Some(SnapshotHealth {
                current: 100.0,
                max: 100.0,
            }),
            active: Some(true),
            applied_input: Some(AppliedInput {
                sequence: 1,
                since_tick: 2,
            }),
            animation: None,
        });
        let decode = |frame| serde_json::from_value::<SnapshotState>(frame).unwrap();
        let (initial, base) = decode(json!({"tick":2,"revision":1,"players":players}))
            .restore(None, None, &ids)
            .unwrap()
            .unwrap();
        let mut changed = players[1];
        changed.position = Some([3.0, 0.0, 0.0]);
        changed.applied_input = None;
        let update = |base| {
            json!({"tick":6,"base":base,"revision":3,
            "players":[CompactPlayer::from(changed)],"acks":[[4,6],null]})
        };
        assert!(
            decode(update(2))
                .restore(Some(&initial), base, &ids)
                .unwrap()
                .is_none()
        );
        let (current, revision) = decode(update(1))
            .restore(Some(&initial), base, &ids)
            .unwrap()
            .unwrap();
        assert_eq!(current.players[0].position, players[0].position);
        assert_eq!(
            current.players[0].applied_input,
            Some(AppliedInput {
                sequence: 4,
                since_tick: 6
            })
        );
        assert_eq!(current.players[1], changed);
        let (unchanged, revision) = decode(json!({"tick":8,"base":3,"revision":3,
            "players":[],"acks":[[5,8],[2,7]]}))
        .restore(Some(&current), revision, &ids)
        .unwrap()
        .unwrap();
        assert_eq!(revision, Some(3));
        assert_eq!(unchanged.players[1].position, changed.position);
        assert_eq!(
            unchanged.players[1].applied_input,
            Some(AppliedInput {
                sequence: 2,
                since_tick: 7
            })
        );
    }

    #[test]
    fn world_deltas_restore_complete_pages_and_skip_unavailable_bases() {
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let initial = ids.map(|id| ObjectSnapshot {
            id,
            active: true,
            position: Some([0.0; 3]),
            rotation: None,
            animation: None,
            outside_interest: false,
        });
        let mut history = WorldHistory::default();
        let mut current = None;
        history.refresh(1, || initial.to_vec());
        history
            .world_packet(0, true, None)
            .apply(&mut current, &ids)
            .unwrap();

        let mut moving = initial;
        moving[0].position = Some([2.0, 0.0, 0.0]);
        moving[0].animation = Some((1, 16, true));
        history.refresh(2, || moving.to_vec());
        let first = history.world_packet(0, true, Some(1));
        assert_eq!(first.objects, [moving[0]]);
        assert_eq!(first.base, Some(1));
        moving[0].active = false;
        moving[0].animation = None;
        history.refresh(3, || moving.to_vec());

        // A reply referencing the lost revision cannot be applied to the first page.
        history
            .world_packet(0, true, Some(2))
            .apply(&mut current, &ids)
            .unwrap();
        assert_eq!(current.as_ref().unwrap().tick, 1);
        history
            .world_packet(0, true, Some(1))
            .apply(&mut current, &ids)
            .unwrap();
        first.apply(&mut current, &ids).unwrap();
        assert_eq!(current.as_ref().unwrap().objects, moving);

        history.refresh(4, || moving.to_vec());
        let unchanged = history.world_packet(0, true, Some(3));
        assert!(unchanged.objects.is_empty());
        unchanged.apply(&mut current, &ids).unwrap();
        let restored = current.as_ref().unwrap();
        assert_eq!(restored.tick, 4);
        assert_eq!(restored.objects, moving);

        for tick in 5..=13 {
            moving[0].position = Some([tick as f32, 0.0, 0.0]);
            history.refresh(tick, || moving.to_vec());
        }
        let full = history.world_packet(0, true, Some(3));
        assert!(full.base.is_none());
        assert_eq!(full.objects, moving);
        assert!(history.world_packet(0, false, None).revision.is_none());
    }

    #[test]
    fn client_resumes_the_same_session_and_ignores_old_snapshots() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let SocketAddr::V4(address) = server.local_addr().unwrap() else {
            unreachable!()
        };
        let players = [Uuid::new_v4(), Uuid::new_v4()];
        let session_id = Uuid::new_v4();
        let mut client = GameClient::connect(address, None, players).unwrap();
        client.track_audio();
        client.audio_sync = true;
        client.session = Some((session_id, players[0]));
        client.sequence = 23;
        client.last_snapshot = Instant::now() - SNAPSHOT_TIMEOUT;
        client.pressed.fill(true);
        client.poll(None).unwrap();
        assert!(client.is_reconnecting());
        assert_eq!(client.pressed, [false; INPUTS.len()]);
        let mut bytes = [0; 1200];
        let (size, address) = server.recv_from(&mut bytes).unwrap();
        let request: Value = serde_json::from_slice(&bytes[..size]).unwrap();
        assert_eq!(
            request,
            json!({"op":"resume","session_id":session_id,"attempt":1,"sequence":23})
        );
        let send = |value: Value| {
            server
                .send_to(&serde_json::to_vec(&value).unwrap(), address)
                .unwrap()
        };
        let snapshot = |tick| {
            json!({"snapshot":{
                "tick":tick,"players":players.map(|id| json!({"id":id,"connected":true})),
            }})
        };
        send(snapshot(98));
        send(json!({"session_id":session_id,"resumed":{"attempt":0,"tick":99,"audio_start":4}}));
        client.poll(None).unwrap();
        assert!(client.is_reconnecting());
        assert!(client.snapshot().is_none());
        send(json!({"session_id":session_id,"resumed":{"attempt":1,"tick":100,"audio_start":9}}));
        client.poll(None).unwrap();
        assert!(!client.is_reconnecting());
        assert_eq!(client.audio.as_ref().unwrap().next, 9);
        assert_eq!(client.input_sequence(), 23);
        send(snapshot(99));
        client.poll(None).unwrap();
        assert!(client.snapshot().is_none());
        send(snapshot(100));
        client.poll(None).unwrap();
        assert_eq!(client.snapshot().unwrap().tick, 100);
        assert_eq!(client.player(), Some(players[0]));
    }
}
