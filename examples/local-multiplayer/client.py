"""Drive one Futty player and print the server's player positions."""

import argparse
from contextlib import suppress
from getpass import getpass
from ipaddress import IPv4Address
import json
import os
import socket
import struct
import time


def player_position(player):
    if "position" in player:
        return player["position"]
    bits = player.get("p")
    return None if bits is None else struct.unpack("<3f", struct.pack("<3I", *bits))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["left", "right", "forward", "backward", "idle"])
    parser.add_argument("--host", default="127.0.0.1", type=IPv4Address)
    parser.add_argument("--port", default=37920, type=int)
    args = parser.parse_args()
    join = {"op": "join", "version": 1}
    if not args.host.is_loopback:
        join["room_code"] = (os.environ.get("FUTTY_ROOM_CODE") or getpass("Room code: ")).strip()
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
        client.connect((str(args.host), args.port))
        client.settimeout(2)

        def request(**message):
            try:
                client.send(json.dumps(message).encode())
                result = json.loads(client.recv(1200))
            except (TimeoutError, ConnectionResetError):
                raise SystemExit(f"No reply from the Futty server at {args.host}:{args.port}") from None
            if "error" in result:
                raise SystemExit(result["error"])
            return result

        joined = request(**join)
        session = {"session_id": joined["session_id"]}
        print(f"Player: {joined['player_id']}", flush=True)
        sequence = 0
        try:
            while True:
                sequence += 1
                actions = [] if args.action == "idle" else [args.action]
                request(op="input", sequence=sequence, actions=actions, **session)
                state = request(op="snapshot", **session)["snapshot"]
                positions = [player_position(player) for player in state["players"]]
                print(f"Tick {state['tick']}: {positions}", flush=True)
                if state["outcome"] is not None:
                    print(f"Result: {state['outcome']}", flush=True)
                    break
                time.sleep(0.1)
        except KeyboardInterrupt:
            pass
        finally:
            with suppress(OSError):
                client.send(json.dumps({"op": "leave", **session}).encode())


if __name__ == "__main__":
    main()
