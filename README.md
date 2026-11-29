# Blind FPS

[**Download for Windows (ZIP)**](https://github.com/hwanghj09/blind-fps/releases/latest/download/Blind-FPS-Windows.zip)

Extract the entire ZIP, then double-click `Game.exe` in the extracted folder.

A Futty-powered 3D capture-and-hold game. Read dark spaces by tapping your cane and following the returning echoes.

- 1v1 and 2v2 on Station Concourse and Blackout Warehouse
- Position-dependent footsteps and multiple wall echoes timed by distance
- Separate Windows client and dedicated Linux server, with public matchmaking
- Offline training with respawning targets, wall echoes, and a capture zone

![Station Concourse menu artwork](examples/blind-fps/art/station.png)

## Play

1. Choose a mode and map, then select **Find match** to enter the public queue. For a private server, enter its room code under **Server settings**.
2. Use **Q** to tap the cane, **G** to ping the objective, and **H** to replay the last echo. **F1** opens the controls. **F3** enables faint terrain silhouettes.
3. Open **Settings** or press **F10** to change bindings, mouse sensitivity, and volume. Choose **Training** to practice solo before joining a match.

The archive also includes `Server.exe` for localhost matches. See the [Korean play, build, and self-hosting guide](examples/blind-fps/README.md) for the four room ports and public TCP relay setup.

## Source

The game scenes and launcher live in [examples/blind-fps](examples/blind-fps). The included engine comes from [Futty](https://github.com/hwanghj09/futty).

```powershell
cargo build --locked -p futty-editor -p futty-mcp
.\target\debug\futty-editor.exe --blind-fps examples/blind-fps
```
