fn fields() { #{ avatar: "" } }

fn on_start(entity) { this.walking = false; }

fn on_update(entity, dt) {
    let avatar_tag = param("avatar");
    if avatar_tag == "" { return; }
    let moving = input_down("MoveForward") || input_down("MoveBackward")
        || input_down("MoveLeft") || input_down("MoveRight");
    if this.walking == moving { return; }
    let avatar = find_tag(avatar_tag);
    if avatar == () { return; }
    this.walking = moving;
    send_event(avatar, if moving { "crew_walk" } else { "crew_idle" });
}

fn on_message(entity, sender, name) {
    if name == "crew_walk" { play_animation(entity, 1, true); }
    if name == "crew_idle" { play_animation(entity, 0, true); }
}
