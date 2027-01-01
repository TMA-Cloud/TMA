//! `cargo xtask demo`: a complete local instance with sample accounts and files,
//! for trying the UI by hand or letting an AI agent drive it: the web app in a
//! browser, the desktop app through `demo ui` (see ui.rs).
//! Postgres, Redis and an S3 bucket run in Docker (docker-compose.demo.yml); the
//! server runs from this checkout and is seeded through its API. Each run starts
//! from empty data and removes everything when it stops, so every test sees the
//! same fresh instance.

mod content;
mod office;
mod seed;
mod ui;

use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

const COMPOSE: &str = "docker-compose.demo.yml";
/// The processes a run started, so `demo down` can stop them after the run itself was killed.
const PIDS: &str = "target/demo.pids";
const DEFAULT_PORT: u16 = 3100;
/// Where a development server looks for tma-office (`office_url` in the server's config.rs).
const OFFICE_PORT: u16 = 3200;
/// A fixed, full-strength key: demo data is throwaway, and `--keep` reads it on the next run.
const DEMO_KEY: &str = "7d3c1f0e9b8a76543210fedcba9876543210fedcba9876543210fedcba987654";

struct Options {
    keep: bool,
    seed_only: bool,
    desktop: bool,
    port: u16,
}

fn parse(args: &[String]) -> Option<Options> {
    let mut options = Options { keep: false, seed_only: false, desktop: false, port: DEFAULT_PORT };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--keep" => options.keep = true,
            "--seed-only" => options.seed_only = true,
            "--desktop" => options.desktop = true,
            "--port" => options.port = rest.next()?.parse().ok()?,
            _ => return None,
        }
    }
    Some(options)
}

const USAGE: &str = "usage: cargo xtask demo [--keep] [--port N] [--seed-only] [--desktop] | demo down | demo ui ...";

/// Entry point for `cargo xtask demo ...`; blocks while the server runs.
pub fn run(args: &[String]) -> bool {
    match args.first().map(String::as_str) {
        Some("down") => return teardown(),
        Some("ui") => return ui::run(&args[1..]),
        _ => {}
    }
    let Some(options) = parse(args) else {
        eprintln!("{USAGE}");
        return false;
    };
    // Loopback only, by address: no firewall prompt, and no IPv6 attempt first.
    let url = format!("http://127.0.0.1:{}", options.port);
    if options.seed_only {
        return seed_and_report(&url) && (!options.desktop || desktop(&url, options.port).is_some());
    }
    // Whatever a stopped or killed run left behind goes first.
    if !options.keep && !teardown() {
        return false;
    }
    if !services_up() {
        return false;
    }
    web_app();
    if !super::run("cargo", &["build", "-p", "tma-server"]) {
        return false;
    }
    let Some(mut server) = start_server(options.port) else {
        return false;
    };
    record(&[std::process::id(), server.id()]);
    let mut app = None;
    let ok = wait_healthy(&url)
        && seed_and_report(&url)
        && (!options.desktop || {
            app = desktop(&url, options.port);
            if let Some(child) = &app {
                record(&[std::process::id(), server.id(), child.id()]);
            }
            app.is_some()
        });
    if ok {
        println!("Server running at {url}. Ctrl+C stops it and removes the demo.");
        wait_for_stop(&mut server);
    }
    for child in [Some(&mut server), app.as_mut()].into_iter().flatten() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let cleaned = options.keep || teardown();
    ok && cleaned
}

/// Until Ctrl+C, or until the server exits on its own.
fn wait_for_stop(server: &mut Child) {
    let Some(rt) = runtime() else { return };
    rt.block_on(async {
        let ctrl_c = tokio::signal::ctrl_c();
        tokio::pin!(ctrl_c);
        loop {
            tokio::select! {
                _ = &mut ctrl_c => return,
                () = tokio::time::sleep(Duration::from_millis(500)) => {}
            }
            if !matches!(server.try_wait(), Ok(None)) {
                return;
            }
        }
    });
}

fn record(pids: &[u32]) {
    let text: Vec<String> = pids.iter().map(u32::to_string).collect();
    let _ = std::fs::write(PIDS, text.join("\n"));
}

/// Stop what an earlier run left running (other than this process), by the ids it recorded.
fn stop_recorded() {
    let Ok(text) = std::fs::read_to_string(PIDS) else { return };
    for pid in text.lines().filter_map(|l| l.trim().parse::<u32>().ok()).filter(|p| *p != std::process::id()) {
        let pid = pid.to_string();
        // The system may have given a dead run's id to another program since.
        if !is_demo_process(&pid) {
            continue;
        }
        let _ = if cfg!(windows) {
            Command::new("taskkill").args(["/PID", &pid, "/F"]).output()
        } else {
            Command::new("kill").arg(&pid).output()
        };
        // It ends a moment later, and until then its Cloud Drive folder cannot be unregistered.
        for _ in 0..50 {
            if !is_demo_process(&pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let _ = std::fs::remove_file(PIDS);
    let _ = std::fs::remove_file(ui::CONTROL);
}

fn is_demo_process(pid: &str) -> bool {
    let output = if cfg!(windows) {
        Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]).output()
    } else {
        Command::new("ps").args(["-p", pid, "-o", "comm="]).output()
    };
    let name = output.map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase()).unwrap_or_default();
    ["xtask", "tma-server", "tma-cloud"].iter().any(|n| name.contains(n))
}

/// Remove the demo: its processes, the desktop demo's Cloud Drive folder, then the
/// containers and their data.
fn teardown() -> bool {
    stop_recorded();
    let app = app_binary();
    if cfg!(windows) && app.is_file() {
        // The demo profile unregisters only its own folder; a real drive stays.
        let _ = Command::new(&app).arg("--forget-drive").env("TMA_CLOUD_DEMO", "http://127.0.0.1").status();
    }
    compose(&["down", "-v", "--remove-orphans"])
}

fn app_binary() -> std::path::PathBuf {
    Path::new("target/debug").join(if cfg!(windows) { "tma-cloud.exe" } else { "tma-cloud" })
}

fn compose(args: &[&str]) -> bool {
    let mut all = vec!["compose", "-f", COMPOSE];
    all.extend(args);
    super::run("docker", &all)
}

fn services_up() -> bool {
    if !compose(&["up", "-d", "--wait", "postgres", "redis", "rustfs"]) || !compose(&["run", "--rm", "bucket"]) {
        return false;
    }
    // Everything but documents works without it, as in an install.
    if std::net::TcpStream::connect(("127.0.0.1", OFFICE_PORT)).is_ok() {
        println!("Documents open with the tma-office that already runs on port {OFFICE_PORT}.");
    } else if !compose(&["up", "-d", "--wait", "tma-office"]) {
        println!("WARNING: tma-office did not start, so documents do not open in the browser.");
    }
    true
}

/// The server serves the web app from apps/tma-cloud-web/dist. Built on every run (Cargo
/// skips what is unchanged), or the demo would show an interface older than the code.
fn web_app() {
    let dir = Path::new("apps/tma-cloud-web");
    let built = Command::new("trunk")
        .args(["build", "--release", "--cargo-profile", "wasm-release"])
        .current_dir(dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !built {
        let shows =
            if dir.join("dist/index.html").is_file() { "shows an OLDER web app" } else { "answers the API only" };
        println!("WARNING: the web app was not built (it needs trunk and code that compiles); the demo {shows}.");
    }
}

fn start_server(port: u16) -> Option<Child> {
    let binary = Path::new("target/debug").join(if cfg!(windows) { "tma-server.exe" } else { "tma-server" });
    let backend = format!("http://127.0.0.1:{port}");
    let port = port.to_string();
    let result = Command::new(&binary)
        .args(["serve", "--with-worker"])
        .envs([
            ("APP_ENV", "development"),
            ("PORT", port.as_str()),
            ("LISTEN_ADDRESS", "127.0.0.1"),
            ("BACKEND_URL", backend.as_str()),
            ("DATABASE_URL", "postgresql://tma:tma-demo@127.0.0.1:55432/tma_demo"),
            ("REDIS_URL", "redis://127.0.0.1:56379/0"),
            ("JWT_SECRET", "tma-demo-jwt-secret-not-for-production"),
            ("FILE_ENCRYPTION_KEY", DEMO_KEY),
            ("FILE_ENCRYPTION_KEY_FILE", ""),
            ("FORCE_INSECURE_COOKIES", "true"),
            ("LOG_LEVEL", "info"),
        ])
        .spawn();
    match result {
        Ok(child) => Some(child),
        Err(e) => {
            eprintln!("Cannot start {}: {e}", binary.display());
            None
        }
    }
}

/// Build the desktop app and open it in its demo profile ("TMA Cloud Demo"), which keeps
/// its own settings, saved sign-in and Cloud Drive folder apart from a real install.
fn desktop(url: &str, port: u16) -> Option<Child> {
    if !super::run("cargo", &["build", "-p", "tma-cloud"]) {
        return None;
    }
    let binary = app_binary();
    // Signed in as the first user here, so the app opens on its files with no typing.
    let token = runtime().and_then(|rt| rt.block_on(seed::session(url))).unwrap_or_default();
    // Agents drive it through `demo ui`, on the next port and loopback only.
    let control = format!("127.0.0.1:{}", port.saturating_add(1));
    let control_token = ui::token();
    let spawned = Command::new(&binary)
        .env("TMA_CLOUD_DEMO", url)
        .env("TMA_CLOUD_DEMO_TOKEN", &token)
        .env("TMA_CLOUD_DEMO_CONTROL", &control)
        .env("TMA_CLOUD_DEMO_CONTROL_TOKEN", &control_token)
        .spawn();
    match spawned {
        Ok(child) => {
            let _ = std::fs::write(ui::CONTROL, format!("{control} {control_token}"));
            println!("Desktop app opened as \"TMA Cloud Demo\" on {url}, signed in as {}.", seed::ACCOUNTS[0].2);
            println!("Drive it with `cargo xtask demo ui screenshot`, `click X Y`, `type TEXT`, `key NAME`.");
            Some(child)
        }
        Err(e) => {
            eprintln!("Cannot start {}: {e}", binary.display());
            None
        }
    }
}

fn runtime() -> Option<tokio::runtime::Runtime> {
    tokio::runtime::Runtime::new().map_err(|e| eprintln!("Cannot start a runtime: {e}")).ok()
}

/// The server migrates the database before it listens, so give it a minute.
fn wait_healthy(url: &str) -> bool {
    let Some(rt) = runtime() else { return false };
    let healthy = rt.block_on(async {
        for _ in 0..120 {
            if let Ok(client) = tma_client::Client::new(url)
                && client.public_signup_status().await.is_ok()
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    });
    if !healthy {
        eprintln!("The server did not answer at {url} within a minute.");
    }
    healthy
}

fn seed_and_report(url: &str) -> bool {
    let Some(rt) = runtime() else { return false };
    let bucket = seed::Bucket { endpoint: "http://127.0.0.1:59000".into() };
    match rt.block_on(seed::seed(url, &bucket)) {
        Ok(seeded) => {
            println!("{}", if seeded { "Demo data created." } else { "Demo data already there." });
            println!("\nOpen {url} and sign in with any of these (password: {}):", seed::PASSWORD);
            for (role, name, email) in seed::ACCOUNTS {
                println!("  {email:<20} {name:<12} {role}");
            }
            println!("Sign-up is open, so new accounts can be made too.\n");
            true
        }
        Err(e) => {
            eprintln!("Seeding failed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn parses_flags() {
        let options = parse(&args(&["--keep", "--port", "3150", "--desktop"])).map(|o| (o.keep, o.desktop, o.port));
        assert_eq!(options, Some((true, true, 3150)));
        assert!(parse(&args(&["--port"])).is_none());
        assert!(parse(&args(&["--bogus"])).is_none());
    }
}
