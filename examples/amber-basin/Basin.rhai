fn cell_key(cell) {
    `${cell[0]}:${cell[1]}:${cell[2]}`
}

fn material_name(kind) {
    ["Slate", "Clay", "Amber"][kind]
}

fn block_at(cell, placed) {
    let key = cell_key(cell);
    let added = placed[key];
    if added != () {
        return [added[0], added[1], true];
    }
    for kind in 0..4 {
        let solid = find_tag(`${kind}/${key}`);
        if solid != () {
            return [kind, solid, false];
        }
    }
    ()
}

fn trace(position, heading, placed) {
    let start = [position.x, position.y, position.z];
    let direction = [heading.x, heading.y, heading.z];
    let cell = [0, 0, 0];
    let stride = [0, 0, 0];
    let edge = [100.0, 100.0, 100.0];
    let interval = [100.0, 100.0, 100.0];
    for axis in 0..3 {
        cell[axis] = floor(start[axis]).to_int();
        let velocity = direction[axis];
        if abs(velocity) > 0.00001 {
            stride[axis] = if velocity > 0.0 { 1 } else { -1 };
            let next = cell[axis] + if velocity > 0.0 { 1 } else { 0 };
            edge[axis] = (next.to_float() - start[axis]) / velocity;
            interval[axis] = abs(1.0 / velocity);
        }
    }

    let previous = ();
    loop {
        let hit = block_at(cell, placed);
        if hit != () { return [cell, previous, hit]; }

        // Advance to the first grid face the ray crosses.
        let axis = if edge[0] <= edge[1] && edge[0] <= edge[2] { 0 }
                   else if edge[1] <= edge[2] { 1 } else { 2 };
        if edge[axis] > 5.0 { return (); }
        previous = cell;
        cell[axis] += stride[axis];
        edge[axis] += interval[axis];
    }
}

fn overlaps_player(cell, position) {
    let x = cell[0].to_float();
    let y = cell[1].to_float();
    let z = cell[2].to_float();
    position.x + 0.3 > x && position.x - 0.3 < x + 1.0 &&
    position.y + 0.1 > y && position.y - 1.65 < y + 1.0 &&
    position.z + 0.3 > z && position.z - 0.3 < z + 1.0
}

fn show_inventory(stock, selected) {
    for kind in 0..3 {
        let marker = if selected == kind { "> " } else { "" };
        set_hud(`slot${kind}`, `${marker}${stock[kind]}`);
    }
}

fn signal_level(placed) {
    let count = 0;
    for x in [-2, 0, 2] {
        let block = placed[`${x}:0:1`];
        if block != () && block[0] == 2 { count += 1; }
    }
    count
}

fn show_signal(lit, count) {
    let message = if lit { "Signal lit / Free build" }
                  else { `Fill the 3 brass sockets (${count}/3)` };
    set_hud("signal", message);
}

fn on_start(entity) {
    this.stock = [8, 0, 0];
    this.placed = #{};
    this.selected = 0;
    this.lit = false;
    this.returning = false;
    this.wheel = 0.0;
    this.repeat_in = 0.0;
    this.focus = "none";
    this.outline = find_tag("block_outline");
    save_checkpoint(entity);
    show_inventory(this.stock, this.selected);
    show_signal(false, 0);
    set_hud("message", "Mine the amber ahead");
}

fn on_fixed_update(entity, dt) {
    if this.outline == () { return; }
    let target = trace(get_position(entity), get_forward(entity), this.placed);
    let focus = if target == () { "none" } else { cell_key(target[0]) };
    if focus != this.focus {
        this.focus = focus;
        send_event(this.outline, focus);
    }
}

fn on_update(entity, dt) {
    if this.returning {
        this.returning = false;
        show_inventory(this.stock, this.selected);
        show_signal(this.lit, signal_level(this.placed));
        set_hud("message", "Returned to camp");
        return;
    }
    let position = get_position(entity);
    if position.y < -2.0 || input_pressed("Retry") {
        restore_checkpoint(entity);
        this.returning = true;
        return;
    }

    let selected = this.selected;
    if input_pressed("Interact") { selected = (selected + 1) % 3; }
    this.wheel += mouse_wheel_y();
    let scroll = this.wheel.to_int();
    if scroll != 0 {
        this.wheel -= scroll.to_float();
        selected = ((selected - scroll) % 3 + 3) % 3;
    }
    if key_pressed("1") { selected = 0; }
    if key_pressed("2") { selected = 1; }
    if key_pressed("3") { selected = 2; }
    let changed = selected != this.selected;
    this.selected = selected;

    this.repeat_in = max(0.0, this.repeat_in - dt);
    let place_pressed = input_pressed("Reload");
    let mine = input_pressed("Fire") || (!place_pressed && this.repeat_in == 0.0 && input_down("Fire"));
    let place = place_pressed || (this.repeat_in == 0.0 && input_down("Reload"));
    if !mine && !place {
        if changed { show_inventory(this.stock, selected); }
        return;
    }
    this.repeat_in = if mine { 0.23 } else { 0.17 };

    let target = trace(position, get_forward(entity), this.placed);
    let message = "Aim at a block within reach";
    if target != () {
        let cell = target[0];
        let face = target[1];
        let block = target[2];
        if mine {
            let kind = block[0];
            if kind == 3 {
                message = "Basalt cannot be mined";
            } else {
                if block[2] {
                    despawn(block[1]);
                    this.placed.remove(cell_key(cell));
                } else {
                    set_active(block[1], false);
                }
                this.stock[kind] += 1;
                spawn_prefab("Mine cue", position.x, position.y - 1.1, position.z);
                message = `${material_name(kind)} +1`;
            }
        } else if this.stock[selected] == 0 {
            message = `No ${material_name(selected)} in your pack`;
        } else if face == () || overlaps_player(face, position) {
            message = "Step back to make room";
        } else if face[1] < 0 || face[1] > 12 || abs(face[0]) > 20 || abs(face[2]) > 20 {
            message = "Outside the building area";
        } else if this.placed.len() >= 48 {
            message = "48 blocks placed. Mine one to make room.";
        } else {
            let name = material_name(selected);
            let root = spawn_prefab(name, face[0] + 0.5, face[1] + 0.5, face[2] + 0.5);
            this.placed[cell_key(face)] = [selected, root];
            this.stock[selected] -= 1;
            spawn_prefab("Place cue", position.x, position.y - 1.1, position.z);
            message = `${name} placed`;
        }
    }

    if !this.lit {
        let count = signal_level(this.placed);
        if count == 3 {
            this.lit = true;
            spawn_prefab("Signal light", 0.5, 6.18, -1.5);
            message = "The basin has a light again";
        }
        show_signal(this.lit, count);
    }
    show_inventory(this.stock, selected);
    set_hud("message", message);
}
