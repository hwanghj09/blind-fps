use std::{
    error::Error,
    fs::OpenOptions,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use futty_runtime::{GameInput, Scene, ScriptValue};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{GameClient, network_hud_bindings, network_objects};

const PACKET_BYTES: usize = 1200;
const RUN_LIMIT: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, Default, Serialize)]
struct Faults {
    dropped: u32,
    delayed: u32,
    duplicated: u32,
}

struct Pending {
    due: Instant,
    to_client: bool,
    bytes: Vec<u8>,
}

struct Relay {
    front: UdpSocket,
    back: UdpSocket,
    client: Option<SocketAddr>,
    enabled: bool,
    packets: [u32; 2],
    faults: Faults,
    pending: Vec<Pending>,
}

impl Relay {
    fn new(server: SocketAddrV4) -> io::Result<Self> {
        let front = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let back = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        back.connect(server)?;
        front.set_nonblocking(true)?;
        back.set_nonblocking(true)?;
        Ok(Self {
            front,
            back,
            client: None,
            enabled: false,
            packets: [0; 2],
            faults: Faults::default(),
            pending: Vec::new(),
        })
    }

    fn address(&self) -> io::Result<SocketAddrV4> {
        match self.front.local_addr()? {
            SocketAddr::V4(addr) => Ok(addr),
            SocketAddr::V6(_) => unreachable!("IPv4 loopback socket"),
        }
    }

    fn tick(&mut self, now: Instant) -> io::Result<()> {
        let mut buffer = [0; PACKET_BYTES];
        for _ in 0..16 {
            match self.front.recv_from(&mut buffer) {
                Ok((size, peer)) => {
                    if *self.client.get_or_insert(peer) == peer {
                        self.forward(now, false, &buffer[..size])?;
                    }
                }
                Err(error) if transient(&error) => break,
                Err(error) => return Err(error),
            }
        }
        for _ in 0..16 {
            match self.back.recv(&mut buffer) {
                Ok(size) => self.forward(now, true, &buffer[..size])?,
                Err(error) if transient(&error) => break,
                Err(error) => return Err(error),
            }
        }
        let mut index = 0;
        while index < self.pending.len() {
            if self.pending[index].due <= now {
                let packet = self.pending.swap_remove(index);
                self.send(packet.to_client, &packet.bytes)?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    fn forward(&mut self, now: Instant, to_client: bool, bytes: &[u8]) -> io::Result<()> {
        if !self.enabled {
            return self.send(to_client, bytes);
        }
        let index = usize::from(to_client);
        self.packets[index] += 1;
        let number = self.packets[index];
        if number.is_multiple_of(7) || self.pending.len() >= 64 {
            self.faults.dropped += 1;
            return Ok(());
        }
        let delay = if number.is_multiple_of(3) { 55 } else { 18 };
        let due = now + Duration::from_millis(delay);
        self.faults.delayed += 1;
        self.pending.push(Pending {
            due,
            to_client,
            bytes: bytes.to_vec(),
        });
        if number.is_multiple_of(5) && self.pending.len() < 64 {
            self.faults.duplicated += 1;
            self.pending.push(Pending {
                due: due + Duration::from_millis(12),
                to_client,
                bytes: bytes.to_vec(),
            });
        }
        Ok(())
    }

    fn send(&self, to_client: bool, bytes: &[u8]) -> io::Result<()> {
        let sent = if to_client {
            let Some(peer) = self.client else {
                return Ok(());
            };
            self.front.send_to(bytes, peer)
        } else {
            self.back.send(bytes)
        };
        match sent {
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
    )
}

#[derive(Default, Serialize)]
struct Checks {
    shared_coin_once: bool,
    reconnect_kept_score: bool,
    both_won: bool,
}

struct CoinHunt {
    players: [Uuid; 2],
    coins: Vec<Uuid>,
    bindings: Vec<String>,
}

impl CoinHunt {
    fn load(path: &Path) -> Result<Self, Box<dyn Error>> {
        let scene = Scene::load(path)?;
        let players = [
            scene
                .player_index()
                .ok_or("Coin Hunt requires player one")?,
            scene
                .local_player_two()
                .ok_or("Coin Hunt requires player two")?,
        ]
        .map(|index| scene.entities[index].uuid);
        let coins: Vec<_> = network_objects(&scene)?
            .into_iter()
            .map(|index| scene.entities[index].uuid)
            .collect();
        let bindings = network_hud_bindings(&scene);
        if coins.len() != 3 || !bindings.iter().any(|name| name == "team_coins") {
            return Err(
                "Use the Co-op Coin Hunt fixture with three network coins and team_coins".into(),
            );
        }
        Ok(Self {
            players,
            coins,
            bindings,
        })
    }

    fn client(&self, address: SocketAddrV4) -> io::Result<GameClient> {
        let mut client = GameClient::connect(address, None, self.players)?;
        client.track_world(self.coins.clone())?;
        client.track_hud(self.bindings.clone());
        Ok(client)
    }
}

fn coin_state(client: &GameClient, score: f64, active: [bool; 3]) -> bool {
    client.hud_values().and_then(|hud| hud.get("team_coins")) == Some(&ScriptValue::Number(score))
        && client
            .world_pages()
            .flat_map(|page| page.objects.iter().map(|coin| coin.active))
            .eq(active)
}

fn reached_center(client: &GameClient, player: usize) -> bool {
    client
        .snapshot()
        .and_then(|state| state.players[player].position)
        .is_some_and(|position| {
            if player == 0 {
                position[0] >= -0.08
            } else {
                position[0] <= 0.08
            }
        })
}

fn until(
    phase: &'static str,
    deadline: Instant,
    mut step: impl FnMut(Instant) -> io::Result<bool>,
) -> io::Result<()> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, phase));
        }
        if step(now).map_err(|error| io::Error::new(error.kind(), format!("{phase}: {error}")))? {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

struct Scenario {
    first: GameClient,
    second: Option<GameClient>,
    relays: [Relay; 2],
    old_faults: Faults,
    checks: Checks,
}

impl Scenario {
    fn new(game: &CoinHunt, server: SocketAddrV4) -> io::Result<Self> {
        let relays = [Relay::new(server)?, Relay::new(server)?];
        Ok(Self {
            first: game.client(relays[0].address()?)?,
            second: Some(game.client(relays[1].address()?)?),
            relays,
            old_faults: Faults::default(),
            checks: Checks::default(),
        })
    }

    fn step(
        &mut self,
        now: Instant,
        first: Option<&GameInput>,
        second: Option<&GameInput>,
    ) -> io::Result<()> {
        for relay in &mut self.relays {
            relay.tick(now)?;
        }
        self.first.poll(first)?;
        if self.first.player().is_some()
            && let Some(client) = &mut self.second
        {
            client.poll(second)?;
        }
        Ok(())
    }

    fn both(&self, check: impl Fn(&GameClient) -> bool) -> bool {
        check(&self.first) && self.second.as_ref().is_some_and(check)
    }

    fn run(&mut self, game: &CoinHunt, server: SocketAddrV4, deadline: Instant) -> io::Result<()> {
        until("clients did not join with zero score", deadline, |now| {
            self.step(now, None, None)?;
            Ok(self.both(|client| coin_state(client, 0.0, [true; 3])))
        })?;
        for relay in &mut self.relays {
            relay.enabled = true;
        }
        let right = GameInput {
            right: true,
            ..Default::default()
        };
        let left = GameInput {
            left: true,
            ..Default::default()
        };
        until(
            "the contested coin was not counted exactly once",
            deadline,
            |now| {
                let move_first = !reached_center(&self.first, 0);
                let move_second = self
                    .second
                    .as_ref()
                    .is_some_and(|client| !reached_center(client, 1));
                self.step(
                    now,
                    move_first.then_some(&right),
                    move_second.then_some(&left),
                )?;
                Ok(
                    self.both(|client| coin_state(client, 1.0, [false, true, true]))
                        && !move_first
                        && !move_second,
                )
            },
        )?;
        self.checks.shared_coin_once = true;

        self.relays[1].enabled = false;
        drop(self.second.take());
        until("the second slot was not released", deadline, |now| {
            self.step(now, None, None)?;
            Ok(self
                .first
                .snapshot()
                .is_some_and(|snapshot| !snapshot.players[1].connected))
        })?;
        self.old_faults = self.relays[1].faults;
        self.relays[1] = Relay::new(server)?;
        self.second = Some(game.client(self.relays[1].address()?)?);
        until(
            "the returning player did not receive the shared score",
            deadline,
            |now| {
                self.step(now, None, None)?;
                Ok(self.both(|client| coin_state(client, 1.0, [false, true, true])))
            },
        )?;
        self.checks.reconnect_kept_score = true;
        self.relays[1].enabled = true;

        until(
            "both clients did not receive team victory with three coins",
            deadline,
            |now| {
                self.step(now, Some(&left), Some(&right))?;
                Ok(self.both(|client| {
                    coin_state(client, 3.0, [false; 3])
                        && client
                            .snapshot()
                            .is_some_and(|snapshot| snapshot.outcome.as_deref() == Some("success"))
                }))
            },
        )?;
        self.checks.both_won = true;
        Ok(())
    }
}

pub fn run(scene: &Path, report_path: Option<&Path>) -> Result<(), Box<dyn Error>> {
    let report = inspect(scene)?;
    let mut report_file = report_path
        .map(|path| OpenOptions::new().write(true).create_new(true).open(path))
        .transpose()?;
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(file) = &mut report_file {
        writeln!(file, "{json}")?;
    }
    println!("{json}");
    match report["error"].as_str() {
        Some(message) => Err(message.to_owned().into()),
        None => Ok(()),
    }
}

pub(crate) fn inspect(scene: &Path) -> Result<Value, Box<dyn Error>> {
    let game = CoinHunt::load(scene)?;
    crate::play::local_server::with_loopback_server(scene, |address| exercise(&game, address))
}

fn exercise(game: &CoinHunt, address: SocketAddrV4) -> Result<Value, Box<dyn Error>> {
    let mut scenario = Scenario::new(game, address)?;
    let start = Instant::now();
    let scenario_result = scenario.run(game, address, start + RUN_LIMIT);
    let faults = [
        scenario.relays[0].faults,
        scenario.old_faults,
        scenario.relays[1].faults,
    ];
    let totals = Faults {
        dropped: faults.iter().map(|fault| fault.dropped).sum(),
        delayed: faults.iter().map(|fault| fault.delayed).sum(),
        duplicated: faults.iter().map(|fault| fault.duplicated).sum(),
    };
    let result = scenario_result.and_then(|()| {
        if totals.dropped > 0 && totals.delayed > 0 && totals.duplicated > 0 {
            Ok(())
        } else {
            Err(io::Error::other(
                "The scenario did not exercise all three packet faults",
            ))
        }
    });
    Ok(json!({
        "format": 1,
        "scenario": "co_op_coin_hunt",
        "passed": result.is_ok(),
        "checks": scenario.checks,
        "faults": totals,
        "elapsed_ms": start.elapsed().as_millis(),
        "error": result.as_ref().err().map(ToString::to_string),
    }))
}
