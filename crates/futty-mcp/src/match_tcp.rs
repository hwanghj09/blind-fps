use std::{
    io::{self, Read, Write},
    net::{SocketAddrV4, TcpStream, UdpSocket},
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    thread,
    time::{Duration, Instant},
};

use super::local_server::MAX_PACKET;

pub(super) enum PacketSocket {
    Udp(UdpSocket),
    Tcp {
        send: SyncSender<Vec<u8>>,
        receive: Receiver<Vec<u8>>,
    },
}

impl PacketSocket {
    pub(super) fn relay(address: SocketAddrV4, map: u8) -> io::Result<Self> {
        if map > 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unknown match map",
            ));
        }
        let (send, outbound) = mpsc::sync_channel(32);
        let (inbound, receive) = mpsc::sync_channel(32);
        thread::Builder::new()
            .name("blind-fps-relay".into())
            .spawn(move || {
                let _ = run(address, map, outbound, inbound);
            })?;
        Ok(Self::Tcp { send, receive })
    }

    pub(super) fn send(&self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Udp(socket) => socket.send(bytes),
            Self::Tcp { send, .. } => {
                send.try_send(bytes.to_vec())
                    .map(|_| bytes.len())
                    .map_err(|error| match error {
                        TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
                        TrySendError::Disconnected(_) => disconnected(),
                    })
            }
        }
    }

    pub(super) fn recv(&self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Udp(socket) => socket.recv(bytes),
            Self::Tcp { receive, .. } => {
                let packet = receive.try_recv().map_err(|error| match error {
                    TryRecvError::Empty => io::Error::from(io::ErrorKind::WouldBlock),
                    TryRecvError::Disconnected => disconnected(),
                })?;
                let size = packet.len().min(bytes.len());
                bytes[..size].copy_from_slice(&packet[..size]);
                Ok(size)
            }
        }
    }
}

fn disconnected() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "Connection to the match relay ended",
    )
}

fn run(
    address: SocketAddrV4,
    map: u8,
    outbound: Receiver<Vec<u8>>,
    inbound: SyncSender<Vec<u8>>,
) -> io::Result<()> {
    let mut stream = TcpStream::connect_timeout(&address.into(), Duration::from_secs(4))?;
    stream.set_nodelay(true)?;
    stream.set_nonblocking(true)?;
    let mut pending = vec![map];
    let mut buffered = Vec::with_capacity(MAX_PACKET * 2);
    let mut chunk = [0; MAX_PACKET * 2];
    let mut last_progress = Instant::now();
    loop {
        let mut progressed = false;
        if pending.is_empty() {
            match outbound.try_recv() {
                Ok(packet) if (1..=MAX_PACKET).contains(&packet.len()) => {
                    pending.extend_from_slice(&(packet.len() as u16).to_be_bytes());
                    pending.extend(packet);
                }
                Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if !pending.is_empty() {
            match stream.write(&pending) {
                Ok(0) => return Err(disconnected()),
                Ok(n) => {
                    pending.drain(..n);
                    progressed = true;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(disconnected()),
            Ok(n) => {
                buffered.extend_from_slice(&chunk[..n]);
                progressed = true;
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
        while buffered.len() >= 2 {
            let size = u16::from_be_bytes([buffered[0], buffered[1]]) as usize;
            if !(1..=MAX_PACKET).contains(&size) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if buffered.len() < size + 2 {
                break;
            }
            let packet = buffered[2..size + 2].to_vec();
            buffered.drain(..size + 2);
            if let Err(TrySendError::Disconnected(_)) = inbound.try_send(packet) {
                return Ok(());
            }
        }
        if progressed {
            last_progress = Instant::now();
        } else if last_progress.elapsed() > Duration::from_secs(8) {
            return Err(io::ErrorKind::TimedOut.into());
        } else {
            thread::sleep(Duration::from_millis(2));
        }
    }
}
