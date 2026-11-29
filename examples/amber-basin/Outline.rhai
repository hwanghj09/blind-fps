fn on_message(entity, sender, name) {
    if name == "none" {
        set_position(entity, 0, -32, 0);
        return;
    }
    let cell = name.split(":");
    set_position(entity, parse_int(cell[0]) + 0.5, parse_int(cell[1]) + 0.5, parse_int(cell[2]) + 0.5);
}
