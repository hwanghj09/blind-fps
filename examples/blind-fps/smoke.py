"""Real UDP peers against an isolated Futty Blind FPS server."""
import argparse
import json
import socket
import struct
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path


def send(peer, **packet):
    peer.send(json.dumps(packet).encode())


def recv(peer, field):
    while True:
        packet = json.loads(peer.recv(1200))
        if "error" in packet:
            raise RuntimeError(packet["error"])
        if field in packet:
            return packet


def z_position(snapshot, slot):
    return struct.unpack("=f", struct.pack("=I", snapshot["players"][slot]["p"][2]))[0]


def smoke(binary, scene, players):
    opponent = players - 1
    spawn_z = -17.5 if players == 2 else -23.5
    with subprocess.Popen([str(binary), "--serve-local", str(scene), "0"], stdout=subprocess.PIPE,
                          universal_newlines=True) as server:
        try:
            address, port = server.stdout.readline().strip().split(":")
            with ExitStack() as stack:
                peers = [stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM)) for _ in range(players)]
                sessions = []
                for peer in peers:
                    peer.settimeout(3)
                    peer.connect((address, int(port)))
                    send(peer, op="join", version=2)
                    joined = recv(peer, "session_id")
                    sessions.append(joined["session_id"])
                    if len(sessions) < players:
                        assert not joined["snapshot"]["arena"]["ready"]
                extra = stack.enter_context(socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
                extra.settimeout(3)
                extra.connect((address, int(port)))
                send(extra, op="join", version=2)
                assert json.loads(extra.recv(1200)) == {"error": "room_full"}
                sequence = 0

                def step(actions=None):
                    nonlocal sequence
                    sequence += 1
                    for slot, (peer, session) in enumerate(zip(peers, sessions)):
                        send(peer, op="input", session_id=session, sequence=sequence,
                             actions=(actions or {}).get(slot, []), aim=[180 if slot % 2 else 0, 0])
                        send(peer, op="snapshot", session_id=session)
                    frames = [recv(peer, "snapshot")["snapshot"] for peer in peers]
                    time.sleep(0.032)
                    return frames

                def wait_until(predicate, action=None, seconds=6):
                    end = time.monotonic() + seconds
                    frames = step()
                    while not predicate(frames):
                        assert time.monotonic() < end, "timed out on " + scene.name + ": " + repr(frames[0]["arena"])
                        frames = step(action(frames) if action else None)
                    return frames

                wait_until(lambda frames: all(frame["arena"]["ready"] for frame in frames))
                wait_until(lambda frames: all(abs(z_position(frame, slot)) <= 2.9 for slot, frame in enumerate(frames)),
                           lambda frames: {slot: ["forward"] for slot, f in enumerate(frames) if abs(z_position(f, slot)) > 2.9},
                           seconds=24)
                frames = step()
                assert frames[0]["arena"]["state"]["contested"]
                assert "p" not in frames[0]["players"][opponent]
                step({0: ["interact"]})
                wait_until(lambda f: any(cue[1] == "cane" for cue in f[opponent]["arena"]["cues"]))
                wait_until(lambda f: bool(f[0]["arena"]["visible"] & (1 << opponent)))
                wait_until(lambda f: f[opponent]["arena"]["respawn"] > 0, lambda _: {0: ["fire"]})
                wait_until(lambda f: f[opponent]["arena"]["respawn"] == 0 and z_position(f[opponent], opponent) < spawn_z, seconds=8)
                wait_until(lambda f: z_position(f[1], 1) < -5, lambda _: {1: ["backward"]})
                wait_until(lambda f: f[0]["arena"]["state"]["score"][0] >= 60, seconds=13)
                send(peers[opponent], op="leave", session_id=sessions[opponent])
                assert recv(peers[opponent], "left")["left"]
                send(peers[0], op="snapshot", session_id=sessions[0])
                waiting = recv(peers[0], "snapshot")["snapshot"]["arena"]
                assert not waiting["ready"] and waiting["state"]["score"] == [0, 0]
                send(peers[opponent], op="join", version=2)
                sessions[opponent] = recv(peers[opponent], "session_id")["session_id"]
                wait_until(lambda f: all(frame["arena"]["ready"] for frame in f))
                assert z_position(step()[opponent], opponent) < spawn_z
                print(scene.name + f": {players} slots, movement, contested zone, private pulse, shot, respawn, capture and score")
        finally:
            server.terminate()
            server.wait(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("--map", choices=("station", "warehouse"))
    parser.add_argument("--solo", action="store_true")
    args = parser.parse_args()
    for key in [args.map] if args.map else ["station", "warehouse"]:
        file = key + ("-1v1" if args.solo else "") + ".futty.scene.ron"
        smoke(args.binary.resolve(), Path(__file__).resolve().with_name(file), 2 if args.solo else 4)
