"""Generate the editable Futty scene and its original pixel art and audio."""

import json
import math
import random
import struct
import uuid
import wave
import zlib
from pathlib import Path


ROOT = Path(__file__).resolve().parent
ASSETS = ROOT / "Assets" / "Futty"
NAMESPACE = uuid.UUID("3ff7106d-395b-44eb-8d65-2d76c511db9c")
MATERIALS = ("Slate", "Clay", "Amber", "Basalt")
BLOCK = "body: Some((motion: Fixed, size: (1.0, 1.0, 1.0), center: (0.0, 0.0, 0.0), mass: 1.0, gravity_scale: 1.0, friction: 0.8, restitution: 0.0, sensor: false))"
PLAYER = "character: Some((radius: 0.3, height: 1.75, origin_height: 1.65, speed: 4.2, jump_speed: 4.9, collision_mask: 4294967295))"
CAMERA = "camera: Some((projection: Perspective, fov: 66.0, size: 5.0, near: 0.05, far: 140.0))"


def uid(key):
    return json.dumps(str(uuid.uuid5(NAMESPACE, key)))


def ref(key):
    return f"Some({uid(key)})" if key else "None"


def vec(values):
    return "(" + ", ".join(str(float(value)) for value in values) + ")"


def look_at(eye, target):
    x, y, z = (end - start for start, end in zip(eye, target))
    pitch = math.atan2(y, math.hypot(x, z)) / 2
    yaw = -math.atan2(x, -z) / 2
    sx, cx, sy, cy = math.sin(pitch), math.cos(pitch), math.sin(yaw), math.cos(yaw)
    return (cy * sx, sy * cx, -sy * sx, cy * cx)


def asset_path(name, extension):
    return ASSETS / f"{uuid.uuid5(NAMESPACE, name)}.{extension}"


def png(path, size, pixel):
    width, height = size

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    rows = [b"\0" + bytes(value for x in range(width) for value in pixel(x, y)) for y in range(height)]
    header = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(b"".join(rows))) + chunk(b"IEND", b""))


def art():
    palettes = {
        "Basalt": ((67, 90, 89), (95, 119, 109)),
        "Slate": ((66, 103, 120), (117, 156, 163)),
        "Clay": ((159, 84, 64), (221, 148, 100)),
        "Amber": ((147, 75, 37), (255, 183, 55)),
    }
    for name, (base, highlight) in palettes.items():
        rng = random.Random(name)

        def pixel(x, y):
            seam = (y + 3 * (x // 8)) % 8 == 0
            if name == "Amber":
                position = (x - 14, y - 16)
                ray = abs(position[0]) + abs(position[1]) * 0.8
                crystal = ray < 9 or (x - 24) ** 2 + (y - 7) ** 2 < 12
                mix = 1.0 - ray * 0.024 if crystal else 0.12
                if abs(x - 12) <= 1 and y in range(12, 19):
                    mix = 1.25
            else:
                mix = (0.24 + (y % 6) * 0.075) if seam else 0.43 + (x * 3 + y) % 7 * 0.04
            if x in (0, 31) or y in (0, 31):
                mix *= 0.47
            noise = rng.randint(-7, 7)
            rgb = tuple(max(0, min(255, round(lo + (hi - lo) * mix + noise))) for lo, hi in zip(base, highlight))
            return (*rgb, 255)

        png(asset_path(name, "png"), (32, 32), pixel)

    def reticle(x, y):
        dx, dy = sorted((abs(x - 12), abs(y - 12)))
        if dx == 0 and 4 <= dy <= 9:
            return (255, 249, 211, 255)
        if dx <= 1 and 3 <= dy <= 10:
            return (18, 32, 34, 235)
        return (0, 0, 0, 0)

    png(asset_path("Reticle", "png"), (25, 25), reticle)

    for name, frequency, duration in [("Mine", 125, 0.145), ("Place", 215, 0.095)]:
        rng = random.Random(name)
        samples = []
        for index in range(round(24000 * duration)):
            time = index / 24000
            envelope = min(1, time * 800) * (1 - time / duration) ** 3
            tone = math.sin(math.tau * (frequency * time - 95 * time**2))
            samples.append(round(18000 * envelope * (0.55 * tone + 0.38 * rng.uniform(-1, 1))))
        with wave.open(str(asset_path(name, "wav")), "wb") as audio:
            audio.setparams((1, 2, 24000, 0, "NONE", "not compressed"))
            audio.writeframes(struct.pack(f"<{len(samples)}h", *samples))


def object_ron(key, name, at, *, scale=(1, 1, 1), color=(1, 1, 1),
               texture=None, tags=(), rotation=(0, 0, 0, 1), material=None, extra=()):
    fields = [f"uuid: {uid(key)}", f"name: {json.dumps(name)}"]
    if tags:
        fields.append(f"tags: {json.dumps(list(tags))}")
    fields.append(f"transform: (translation: {vec(at)}, rotation: {vec(rotation)}, scale: {vec(scale)})")
    fields += [f"color: {vec(color)}", "spin: false"]
    if texture:
        fields.append(f"texture: {ref(texture)}")
    if material:
        fields.append(f"material: {ref(material)}")
    return "(" + ", ".join(fields + list(extra)) + ")"


def outline():
    root = "outline-root"
    yield object_ron(root, "Target outline", (0, -32, 0), tags=("block_outline",),
                     extra=("primitive: Plane", f"script: {ref('Outline')}"))
    for axis in range(3):
        for first in (-0.502, 0.502):
            for second in (-0.502, 0.502):
                position = [0.0, 0.0, 0.0]
                position[(axis + 1) % 3] = first
                position[(axis + 2) % 3] = second
                size = [0.016, 0.016, 0.016]
                size[axis] = 1.018
                yield object_ron(f"edge:{axis}:{first}:{second}", "Outline edge", position, scale=size,
                                 material="Outline ink", extra=(f"parent: {ref(root)}",))


def world():
    cells = {}
    for z in range(-9, 11):
        for x in range(-10, 11):
            boundary = (x / 9.9) ** 2 + ((z - 0.5) / 10) ** 2
            if boundary <= 1.03 + (0.08 * math.sin(z * 1.7)):
                cells[x, -1, z] = 3
                height = max(
                    0, int(4.5 - math.hypot(x + 7, (z + 4) * 0.85)),
                    int(3.6 - math.hypot(x - 7, (z + 4) * 0.75)),
                    int(2.7 - math.hypot(x - 7, z - 4)),
                    int(2.3 - math.hypot(x + 6, z - 5)),
                )
                for y in range(height):
                    cells[x, y, z] = int((x * 17 + z * 31 + y * 3) % 7 < 3)

    for x in (-2, 0, 2):
        cells[x, 0, 4] = 0
        cells[x, 1, 4] = 2
    for x, y, z in [(-5, 0, 1), (5, 0, 1), (-7, 2, -3), (7, 1, -2), (-4, 0, -5), (3, 0, -5)]:
        cells[x, y, z] = 2

    for x in (-1, 0, 1):
        cells[x, 0, -2] = 3
    cells[0, 1, -2] = 3
    for x in (-3, 3):
        cells[x, 0, -3] = 3
        cells[x, 1, -3] = 3

    scene = []
    for (x, y, z), kind in sorted(cells.items(), key=lambda item: (item[1], item[0])):
        name = MATERIALS[kind]
        shade = 0.83 + ((17 * x + 7 * y + 31 * z) % 7) * 0.028
        scene.append(object_ron(f"cell:{x}:{y}:{z}", name, (x + 0.5, y + 0.5, z + 0.5),
                               texture=name, color=(shade,) * 3, tags=(f"{kind}/{x}:{y}:{z}",), extra=(BLOCK,)))

    scene.append(object_ron("water", "Turquoise basin", (0, -0.82, 0),
                            scale=(190, 0.18, 190), color=(0.065, 0.33, 0.43)))
    for index, (x, z, width, height) in enumerate([(-25, -24, 9, 5), (-19, -28, 6, 9),
            (-14, -28, 7, 7), (-8, -31, 8, 4), (17, -24, 7, 5), (23, -22, 5, 9), (29, -23, 9, 6)]):
        scene.append(object_ron(f"far:{index}", "Distant escarpment", (x, height / 2 - 1.6, z),
                                scale=(width, height, 5.0), color=(0.22, 0.36, 0.42)))

    for x in (-2, 0, 2):
        for index, (dx, dz, size) in enumerate([(0.08, 0.5, (0.08, 0.06, 0.94)),
                (0.92, 0.5, (0.08, 0.06, 0.94)), (0.5, 0.08, (0.94, 0.06, 0.08)), (0.5, 0.92, (0.94, 0.06, 0.08))]):
            scene.append(object_ron(f"socket:{x}:{index}", "Brass signal socket", (x + dx, 0.03, 1 + dz),
                                    scale=size, material="Brass"))
    for x in (-2.5, 3.5):
        scene.append(object_ron(f"post:{x}", "Observatory marker", (x, 2.12, -2.5),
                                scale=(0.36, 0.24, 0.36), material="Brass"))
    scene.append(object_ron("receiver", "Signal receiver", (0.5, 2.16, -1.5),
                            scale=(0.64, 0.32, 0.64), material="Brass"))
    sun_rotation = (-0.38, -0.26, -0.11, 0.88)
    sun_rotation = tuple(value / math.hypot(*sun_rotation) for value in sun_rotation)
    scene.append(object_ron("sun", "Morning sun", (0, 8, 0), rotation=sun_rotation,
                            extra=("light: Some((kind: Directional, color: (1.0, 0.89, 0.74), intensity: 1.25, range: 24.0, cast_shadows: true, shadow_distance: 28.0))",)))
    return scene


def hud(name, label, anchor, offset, size, color, *, binding="", text=17, image=None):
    kind = "Image" if image else "Text"
    image_field = f", image: {ref(image)}" if image else ""
    return (f"(id: {uid(name)}, kind: {kind}, label: {json.dumps(label)}, binding: {json.dumps(binding)}, "
            f"anchor: {anchor}, offset: {vec(offset)}, size: {vec(size)}, color: {color}, text_size: {float(text)}{image_field})")


def generate():
    ASSETS.mkdir(parents=True, exist_ok=True)
    art()
    player = object_ron("player", "Basin surveyor", (0.5, 1.65, 7.5), tags=("player",), extra=(
        CAMERA, PLAYER, f"script: {ref('Basin')}", "audio_listener: Some((volume: 0.8))"))
    eye = (13.5, 12.0, 17.0)
    overlook_lens = CAMERA.replace("66.0", "46.0")
    overlook = object_ron("overview", "Basin overview", eye, rotation=look_at(eye, (0, 0.5, 0)), extra=(overlook_lens,))
    entities = ",\n        ".join([player, overlook, *world(), *outline()])
    prefab_objects = {name: object_ron(f"template:{name}", name, (0, 0, 0), texture=name, extra=(BLOCK,)) for name in MATERIALS[:3]}
    for action in ("Mine", "Place"):
        name = f"{action} cue"
        audio = f"audio_source: Some((clip: {uid(action)}, volume: 0.7, looping: false, start: OnPlay))"
        prefab_objects[name] = object_ron(f"template:{name}", name, (0, 0, 0), scale=(0.01,) * 3,
                                          extra=(audio, f"script: {ref('Cue')}"))
    prefab_objects["Signal light"] = object_ron("beam", "Signal light", (0, 0, 0),
                                               scale=(0.26, 7.8, 0.26), material="Glow")
    prefabs = ",\n        ".join(f"{uid('prefab:' + name)}: (name: {json.dumps(name)}, entities: [{entity}])"
                                  for name, entity in prefab_objects.items())
    scripts = ("Basin", "Cue", "Outline")
    asset_kinds = {**dict.fromkeys((*MATERIALS, "Reticle"), "Texture"),
                   **dict.fromkeys(scripts, "Script"), "Mine": "Wav", "Place": "Wav"}
    assets = ",\n        ".join(f"(id: {uid(name)}, name: {json.dumps(name)}, kind: {kind})" for name, kind in asset_kinds.items())
    sources = ",\n        ".join(f"{uid(name)}: {json.dumps((ROOT / (name + '.rhai')).read_text(encoding='utf-8'))}"
                                    for name in scripts)
    cream, gold, cool, clay = (234, 238, 218), (255, 198, 91), (165, 216, 224), (252, 168, 133)
    widgets = [
        hud("title", "AMBER BASIN", "TopLeft", (20, 18), (174, 36), cream, text=21),
        hud("objective", "SIGNAL TOWER", "TopRight", (20, 18), (318, 55), gold, binding="signal"),
        hud("crosshair", "", "Center", (0, 0), (25, 25), (255, 255, 255), image="Reticle"),
        hud("toast", "", "BottomLeft", (16, 109), (310, 28), cream, binding="message", text=13),
        hud("slate", "1  SLATE", "BottomLeft", (16, 49), (96, 53), cool, binding="slot0"),
        hud("clay", "2  CLAY", "BottomLeft", (123, 49), (96, 53), clay, binding="slot1"),
        hud("amber", "3  AMBER", "BottomLeft", (230, 49), (96, 53), gold, binding="slot2"),
        hud("movement", "WASD Move  SPACE Jump  CTRL Sprint  SHIFT Slow",
            "BottomLeft", (16, 16), (310, 27), cream, text=11),
        hud("controls", "LMB Mine  RMB Place  Wheel / 1-3  ESC Pause",
            "BottomRight", (16, 16), (286, 27), cream, text=11),
    ]
    widgets_ron = ",\n        ".join(widgets)
    scene = f'''(
    format_version: 19,
    scene_uuid: {uid('scene')},
    name: "Amber Basin",
    entities: [
        {entities}
    ],
    assets: [
        {assets}
    ],
    materials: {{
        {uid('Brass')}: (name: "Brass", color: (0.78, 0.42, 0.105), surface: (roughness: 0.46, emission: (0.98, 0.61, 0.22), emission_strength: 0.28)),
        {uid('Glow')}: (name: "Glow", color: (1.0, 0.68, 0.12), surface: (roughness: 0.6, emission: (1.0, 0.55, 0.09), emission_strength: 2.4)),
        {uid('Outline ink')}: (name: "Outline ink", color: (0.14, 0.20, 0.19), surface: (roughness: 0.86, emission: (0.90, 0.74, 0.38), emission_strength: 0.74)),
    }},
    prefabs: {{
        {prefabs}
    }},
    script_sources: {{
        {sources}
    }},
    main_camera: {ref('player')},
    sky: true,
    hud: [
        {widgets_ron}
    ],
    input: (bindings: {{"MoveForward": "W", "MoveBackward": "S", "MoveLeft": "A", "MoveRight": "D", "Jump": "Space", "Fire": "Mouse1", "Reload": "Mouse2", "Interact": "E", "Retry": "Enter"}}, sensitivity: None, capture_mouse: true),
)
'''
    (ROOT / "Amber Basin.futty.scene.ron").write_text(scene, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    generate()
