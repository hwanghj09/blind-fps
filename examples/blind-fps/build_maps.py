"""Generate the competitive arenas and the standalone training range."""
from pathlib import Path
from uuid import UUID, uuid5
import math

ROOT = Path(__file__).resolve().parent
NAMESPACE = UUID("26ed30df-850c-49ff-8854-1348cc798915")
BODY = ("body: Some((motion: Fixed, size: (1.0, 1.0, 1.0), center: (0.0, 0.0, 0.0),"
        " mass: 1.0, gravity_scale: 1.0, friction: 0.6, restitution: 0.0, sensor: false)),")
CAMERA = "camera: Some((projection: Perspective, fov: 71.0, size: 5.0, near: 0.05, far: 100.0)),"
CHARACTER = ("character: Some((radius: 0.32, height: 1.8, origin_height: 1.55,"
             " speed: 1.70, jump_speed: 0.0, collision_mask: 4294967295)), health: Some((max: 100.0)),")


def ron_vec(values):
    return "(" + ", ".join(f"{v:.5f}" for v in values) + ")"


def write_scene(map_key, title, solo=False):
    scene_key = map_key + ('-1v1' if solo else '')
    training = map_key == "training"
    def key(name):
        return str(uuid5(NAMESPACE, scene_key + "/" + name))

    items = []

    def add(name, position, scale, color, *, rotation=(0, 0, 0, 1), body=False, tags=(), parent=None, extra=""):
        fields = [
            f'uuid: "{key(name)}", name: "{name}", spin: false,',
            f"transform: (translation: {ron_vec(position)}, rotation: {ron_vec(rotation)}, scale: {ron_vec(scale)}),",
            f"color: {ron_vec(color)},",
        ]
        if tags:
            fields += ["tags: [" + ", ".join(f'"{tag}"' for tag in tags) + "],"]
        if parent:
            fields += [f'parent: Some("{key(parent)}"),']
        if body:
            fields += [BODY]
        if extra:
            fields += [extra]
        items.append("        (\n" + "\n".join("            " + field for field in fields) + "\n        ),")

    def box(name, x, z, width, depth, height, color):
        add(name, (x, height / 2, z), (width, height, depth), color, body=True)

    def mirrored(name, x, z, width, depth, height, color):
        box(name + " North", x, z, width, depth, height, color)
        box(name + " South", -x, -z, width, depth, height, color)

    spawns = [(0, 18), (0, -18)] if solo else [(-2, 24), (2, -24), (2, 24), (-2, -24)]
    if training:
        spawns = [(0, 8), (0, 2.7), (-3.2, 1.0), (4, -5.8)]
    for slot, (x, z) in enumerate(spawns):
        name = f"Slot {slot + 1}"
        color = (0.19, 0.80, 1.0) if slot % 2 == 0 else (1.0, 0.58, 0.23)
        facing_in = slot == 0 or slot == 2 if training else z > 0
        rotation = (0, 0, 0, 1) if facing_in else (0, 1, 0, 0)
        add(name, (x, 1.55, z), (1, 1, 1), color, rotation=rotation,
            tags=("network_player",), extra=CAMERA + " " + CHARACTER)
        for part, y, width, height, depth in [
            ("helmet", 0.07, 0.36, 0.33, 0.35), ("body", -0.37, 0.63, 0.56, 0.34),
            ("legs", -0.95, 0.44, 0.54, 0.30),
        ]:
            add(f"{name} {part}", (0, y, 0), (width, height, depth), color, parent=name)

    station = map_key == "station"
    floor = (0.33, 0.47, 0.51) if station else (0.36, 0.39, 0.42)
    width, length = (20, 32) if training else (48, 57)
    add("Floor", (0, -0.25, 0), (width, 0.5, length), floor, body=True)
    mirrored("Long Wall", -(width - 1) / 2, 0, 1, length, 5, (0.32, 0.41, 0.51))
    mirrored("End Wall", 0, (length - 1) / 2, width, 1, 5, (0.32, 0.41, 0.51))
    if training:
        add("Rubber lane", (0, 0.012, 0), (7, 0.02, 6),
            (0.16, 0.29, 0.30), tags=("blind_fps_rubber",))
        add("Metal lane", (0, 0.012, -5), (7, 0.02, 4),
            (0.53, 0.55, 0.47), tags=("blind_fps_metal",))
        box("Left echo wall", -4.6, 7.2, 0.9, 4.6, 3.2, (0.38, 0.53, 0.58))
        box("Right echo wall", 5, 5.5, 0.9, 5.7, 3.2, (0.38, 0.53, 0.58))
        box("Target cover", 5.3, -3.8, 1.3, 0.8, 1.8, (0.51, 0.42, 0.29))
        add("Range signal", (-4.1, 2.5, -9), (0.6, 0.4, 1.2),
            (0.27, 0.63, 0.62), tags=("blind_fps_landmark",))
    else:
        for suffix, sign in [("North", -1), ("South", 1)]:
            x, z = ((11, -14) if station else (-9, -10))
            tags = ("blind_fps_rubber",) if station else ("blind_fps_metal",)
            add("Alternate Floor " + suffix, (-x * sign, 0.012, -z * sign),
                (8 if station else 7, 0.02, 20 if station else 16),
                (0.16, 0.29, 0.30) if station else (0.53, 0.55, 0.47), tags=tags)
    if station:
        mirrored("Ticket Office", 7.5, 12, 2.5, 8, 3.1, (0.39, 0.55, 0.58))
        mirrored("Support Pillar", -6.5, 4.8, 1.3, 1.3, 4.6, (0.48, 0.59, 0.58))
        mirrored("Second Support Pillar", 5.1, -5.6, 1.3, 1.3, 4.6, (0.48, 0.59, 0.58))
        mirrored("Closed Turnstiles", 12.5, -2, 5, 1.4, 1.1, (0.70, 0.64, 0.40))
        mirrored("Station Kiosk", -16, 13, 4, 2.5, 2, (0.36, 0.43, 0.49))
        add("Fan", (-5.6, 3.3, 0), (1.6, 0.4, 1.6), (0.27, 0.63, 0.62), tags=("blind_fps_landmark",))
    elif not training:
        mirrored("Primary Cargo Rack", -7.5, 12, 3.2, 9.6, 4.3, (0.60, 0.38, 0.23))
        mirrored("Secondary Cargo Rack", 13, 12, 3.2, 9.6, 4.3, (0.60, 0.38, 0.23))
        mirrored("Tall Crates", -6.1, 2.6, 2.2, 4.7, 2.4, (0.49, 0.40, 0.29))
        mirrored("Low Crates", 8.2, -5.5, 4.6, 2.5, 1.4, (0.57, 0.46, 0.30))
        mirrored("Side Rack", 15, -5, 2.8, 7.6, 3.8, (0.60, 0.42, 0.25))
        add("Cooler", (0, 3.3, -6.2), (2.1, 0.5, 2.1), (0.55, 0.65, 0.60), tags=("blind_fps_landmark",))

    zone_z = -9 if training else 0
    zone_tags = ("blind_fps_zone", "blind_fps_training") if training else ("blind_fps_zone",)
    add("Capture Center", (0, 0.035, zone_z), (0.52, 0.018, 0.52), (1, 0.67, 0.35), tags=zone_tags)
    for i in range(40):
        a = math.tau * i / 40
        add(f"Capture Mark {i}", (4.2 * math.sin(a), 0.036, zone_z + 4.2 * math.cos(a)),
            (0.40, 0.023, 0.08), (0.94, 0.64, 0.36), rotation=(0, math.sin(a/2), 0, math.cos(a/2)))
    for z in (range(-10, 11, 10) if training else range(-20, 21, 10)):
        add(f"Ceiling Beam {z}", (0, 4.85, z), (width - 6, 0.18, 0.25), (0.28, 0.39, 0.49))
        add(f"Strip Light {z}", (0, 4.70, z), (9, 0.05, 0.10),
            (0.57, 0.86, 0.91) if station else (0.96, 0.63, 0.35))

    content = f"""(
    format_version: 19,
    dimension: ThreeD,
    scene_uuid: "{key('scene')}",
    name: "{title}",
    sky: false,
    input: (capture_mouse: true),
    main_camera: Some("{key('Slot 1')}"),
    entities: [
{chr(10).join(items)}
    ],
)
"""
    (ROOT / f"{scene_key}.futty.scene.ron").write_text(content, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    write_scene("station", "Blind FPS - Station Concourse")
    write_scene("warehouse", "Blind FPS - Blackout Warehouse")
    write_scene("station", "Blind FPS - Station Concourse 1v1", solo=True)
    write_scene("warehouse", "Blind FPS - Blackout Warehouse 1v1", solo=True)
    write_scene("training", "Blind FPS - Training Ground")
