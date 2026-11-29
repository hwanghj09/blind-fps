fn on_start(entity) {
    this.remaining = 0.35;
}

fn on_update(entity, dt) {
    this.remaining -= dt;
    if this.remaining <= 0.0 { despawn(entity); }
}
