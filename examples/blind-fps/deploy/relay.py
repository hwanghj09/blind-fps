"""Forward the fixed Blind FPS rooms over TCP without changing the Futty packets."""
import argparse
import asyncio
import ipaddress
import json
import struct
from uuid import UUID

PORTS = (37930, 37931, 37932, 37933)
MAX_PACKET = 1200
MAX_CLIENTS = 16


class Replies(asyncio.DatagramProtocol):
    def __init__(self, writer):
        self.writer = writer
        self.session = None

    def datagram_received(self, data, address):
        if not 0 < len(data) <= MAX_PACKET or self.writer.transport.is_closing():
            return
        if self.session is None:
            try:
                value = json.loads(data)
                self.session = str(UUID(value["session_id"]))
            except (ValueError, KeyError, TypeError):
                pass
        if self.writer.transport.get_write_buffer_size() >= 24 * 1024:
            self.writer.close()
        else:
            self.writer.write(struct.pack("!H", len(data)) + data)


async def serve(bind, port, upstream):
    loop = asyncio.get_event_loop()
    active = 0

    async def client(reader, writer):
        nonlocal active
        if active >= MAX_CLIENTS:
            writer.close()
            return
        active += 1
        transport = None
        replies = Replies(writer)
        try:
            map_index = (await asyncio.wait_for(reader.readexactly(1), 3))[0]
            if map_index >= len(PORTS):
                return
            transport, _ = await loop.create_datagram_endpoint(
                lambda: replies, remote_addr=(upstream, PORTS[map_index]))
            tokens = 128
            previous = loop.time()
            while True:
                header = await asyncio.wait_for(reader.readexactly(2), 8)
                size = struct.unpack("!H", header)[0]
                if not 0 < size <= MAX_PACKET:
                    return
                data = await asyncio.wait_for(reader.readexactly(size), 3)
                now = loop.time()
                tokens = min(128, tokens + (now - previous) * 180) - 1
                previous = now
                if tokens < 0:
                    return
                transport.sendto(data)
        except (asyncio.TimeoutError, asyncio.IncompleteReadError, OSError):
            pass
        finally:
            if transport is not None:
                if replies.session:
                    transport.sendto(json.dumps({"op": "leave", "session_id": replies.session}).encode())
                transport.close()
            writer.close()
            active -= 1

    server = await asyncio.start_server(client, bind, port, limit=4 * MAX_PACKET)
    try:
        await loop.create_future()
    finally:
        server.close()
        await server.wait_closed()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bind", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=3000)
    parser.add_argument("--upstream", required=True, type=ipaddress.IPv4Address)
    args = parser.parse_args()
    if not (args.upstream.is_loopback or args.upstream.is_private):
        parser.error("upstream must be a local or private IPv4 address")
    asyncio.get_event_loop().run_until_complete(serve(args.bind, args.port, str(args.upstream)))
