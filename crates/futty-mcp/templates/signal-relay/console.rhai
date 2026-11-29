fn fields() { #{ owner: "" } }

fn on_start(entity) { this.activated = false; }

fn on_interact(entity, actor) {
    if this.activated || !(actor == find_tag(param("owner"))) { return; }
    let gate = find_tag("relay_gate");
    if gate == () { return; }
    this.activated = true;
    play_animation(entity, 2, false);
    send_event(gate, "charged");
}
