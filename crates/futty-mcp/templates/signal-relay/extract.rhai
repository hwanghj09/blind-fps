fn on_update(entity, dt) {
    if game_get("relay_ready") != true { return; }
    if find_nearby(entity, "relay_crew", 2.8).len == 2 {
        set_hud("stage", "Crew extracted");
        finish_game("success");
    }
}
