fn on_start(entity) {
    this.relays = 0;
    game_set("relay_ready", false);
    set_hud("relays", 0);
    set_hud("stage", "Use E on your matching console");
}

fn on_message(entity, sender, name) {
    if name != "charged" || this.relays >= 2 { return; }
    this.relays += 1;
    set_hud("relays", this.relays);
    if this.relays == 2 {
        game_set("relay_ready", true);
        set_hud("stage", "Gate open. Reach the mint pad together");
        set_active(entity, false);
    }
}
