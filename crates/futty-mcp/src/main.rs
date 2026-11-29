fn main() -> Result<(), Box<dyn std::error::Error>> {
    let usage = "Usage: futty-mcp <workspace> | --serve-local <scene.ron> [port] | --serve-lan <scene.ron> <private-ipv4:port> | --chaos-lab <coin-hunt-scene.ron> [report.json]\nPackaged Server / Server.exe: [--host-local [port] | --host-lan <private-ipv4:port>]";
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first
        .as_ref()
        .is_none_or(|mode| mode == "--host-local" || mode == "--host-lan")
    {
        let executable = std::env::current_exe()?;
        let root = executable.parent().ok_or("Missing package directory")?;
        if first.is_none() && !root.join(futty_build::MANIFEST).is_file() {
            return Err(usage.into());
        }
        let launch = futty_build::Launch::load(root)?;
        if !launch.multiplayer {
            return Err(
                "Expected a multiplayer package manifest next to the server executable".into(),
            );
        }
        let scene = launch.start_scene(root)?;
        let bind = args.next();
        if args.next().is_some() {
            return Err(usage.into());
        }
        if first.as_ref().is_some_and(|mode| mode == "--host-lan") {
            let address = bind.ok_or(usage)?.to_string_lossy().parse()?;
            return futty_mcp::serve_lan_game(&scene, address);
        }
        let port = bind.map(|arg| arg.to_string_lossy().parse()).transpose()?;
        return futty_mcp::serve_local_game(&scene, port.unwrap_or(futty_mcp::DEFAULT_SERVER_PORT));
    }
    let first = first.ok_or(usage)?;
    if first == "--chaos-lab" {
        let scene = args.next().ok_or(usage)?;
        let report = args.next();
        if args.next().is_some() {
            return Err(usage.into());
        }
        return futty_mcp::run_chaos_lab(
            std::path::Path::new(&scene),
            report.as_deref().map(std::path::Path::new),
        );
    }
    if first == "--serve-local" {
        let scene = args.next().ok_or(usage)?;
        let port = args
            .next()
            .map(|arg| arg.to_string_lossy().parse::<u16>())
            .transpose()?;
        if args.next().is_some() {
            return Err(usage.into());
        }
        return futty_mcp::serve_local_game(
            std::path::Path::new(&scene),
            port.unwrap_or(futty_mcp::DEFAULT_SERVER_PORT),
        );
    }
    if first == "--serve-lan" {
        let scene = args.next().ok_or(usage)?;
        let address = args.next().ok_or(usage)?.to_string_lossy().parse()?;
        if args.next().is_some() {
            return Err(usage.into());
        }
        return futty_mcp::serve_lan_game(std::path::Path::new(&scene), address);
    }
    futty_mcp::run(std::path::Path::new(&first), None)
}
