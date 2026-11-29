#!/usr/bin/env python3
"""Regenerate the embedded original textures and synthesized audio for Signal Relay."""

import hashlib
import json
import math
from pathlib import Path
import runpy
import struct
import uuid
import wave


ROOT = Path(__file__).resolve().parents[1]
PACK = ROOT / "crates/futty-mcp/templates/signal-relay"
BASE_ID = 0x5c16e17868284b3183f184272ccf0000
MODEL = "examples/animation-playground/Assets/Futty/6c5cb6d0-3ec5-4142-8af3-368c0c033dde.glb"
RATE = 22050


def write_wave(name, seconds, sample):
    with wave.open(str(PACK / name), "wb") as output:
        output.setparams((1, 2, RATE, 0, "NONE", "not compressed"))
        output.writeframes(b"".join(
            struct.pack("<h", round(32767 * sample(frame / RATE)))
            for frame in range(round(RATE * seconds))
        ))


def ambience(time):
    chord = int(time / 2) % 3
    position = (time % 2) / 2
    rising = math.sin(math.pi * position) ** 2
    tones = ((98, 147, 196), (82, 123, 165), (110, 147, 220))[chord]
    return 0.043 * rising * sum(math.sin(math.tau * note * time) for note in tones)


def signal(time):
    phase = min(time / 0.55, 1)
    envelope = min(time / 0.016, 1) * (1 - phase) ** 2
    low = math.sin(math.tau * 523.25 * time)
    high = math.sin(math.tau * 783.99 * time)
    return envelope * (0.23 * low + 0.15 * high)


def main():
    helpers = runpy.run_path(str(ROOT / "scripts/generate-prototype-assets.py"))
    canvas, rect, png = (helpers[name] for name in ("canvas", "rect", "png"))
    deck = canvas(128, 128)
    rect(deck, 128, 128, 0, 0, 128, 128, (29, 42, 56))
    for y in range(0, 128, 32):
        for x in range(0, 128, 32):
            shade = 53 + (x + y) % 9
            rect(deck, 128, 128, x + 1, y + 1, x + 31, y + 31, (shade, shade + 15, shade + 25))
            rect(deck, 128, 128, x + 2, y + 2, x + 29, y + 3, (85, 111, 128))
            rect(deck, 128, 128, x + 5, y + 5, x + 7, y + 7, (28, 41, 54))
    png(PACK / "deck.png", 128, 128, deck)

    hud = canvas(192, 56)
    rect(hud, 192, 56, 0, 0, 192, 56, (12, 23, 37), 233)
    rect(hud, 192, 56, 0, 0, 192, 2, (62, 214, 220))
    rect(hud, 192, 56, 5, 8, 8, 48, (62, 214, 220))
    png(PACK / "hud.png", 192, 56, hud)
    write_wave("signal.wav", 0.55, signal)
    write_wave("ambience.wav", 6.0, ambience)

    assets = [(ROOT / MODEL, "glb", "Beacon Bot rig with Idle, Walk and Signal", "examples/animation-playground/model.py")]
    assets.extend((PACK / filename, filename.rsplit(".", 1)[-1], name, "scripts/generate-signal-relay-assets.py") for filename, name in (
        ("deck.png", "Mechanically patterned floor"), ("hud.png", "Relay status panel"),
        ("signal.wav", "Console activation cue"), ("ambience.wav", "Looping background music"),
    ))
    manifest = {"schema_version": 1, "quality": "procedural prototype", "art_direction": "art-direction.md",
                "license_note": "Original Futty repository sources are listed per asset. Distribution follows the project license.", "assets": []}
    for index, (file, extension, name, source) in enumerate(assets, start=1):
        manifest["assets"].append({"name": name, "path": f"Assets/Futty/{uuid.UUID(int=BASE_ID + index)}.{extension}",
                                   "source": source, "sha256": hashlib.sha256(file.read_bytes()).hexdigest()})
    (PACK / "asset-manifest.json").write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
