//! `cargo xtask demo`: a complete local instance with sample accounts and files,
//! for trying the UI by hand or letting an AI agent drive it in a browser.
//! Postgres, Redis and an S3 bucket run in Docker (docker-compose.demo.yml); the
//! server runs from this checkout, is seeded through its API, and keeps running.

mod content;
mod seed;

use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

const COMPOSE: &str = "docker-compose.demo.yml";
const DEFAULT_PORT: u16 = 3100;
/// A fixed, full-strength key: demo data is throwaway, and a fixed key keeps it readable across runs.
const DEMO_KEY: &str = "7d3c1f0e9b8a76543210fedcba9876543210fedcba9876543210fedcba987654";

struct Options {
    reset: bool,
    seed_only: bool,
    desktop: bool,
    port: u16,
}

fn parse(args: &[String]) -> Option<Options> {
    let mut options = Options { reset: false, seed_only: false, desktop: false, port: DEFAULT_PORT };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--reset" => options.reset = true,
            "--seed-only" => options.seed_only = true,
            "--desktop" => options.desktop = true,
            "--port" => options.port = rest.next()?.parse().ok()?,
            _ => return None,
        }
    }
    Some(options)
}

const USAGE: &str = "usage: cargo xtask demo [--reset] [--port N] [--seed-only] [--desktop] | demo down";

/// Entry point for `cargo xtask demo ...`; blocks while the server runs.
pub fn run(args: &[String]) -> bool {
    if args.first().map(String::as_str) == Some("down") {
        return compose(&["down", "-v"]);
    }
    let Some(options) = parse(args) else {
        eprintln!("{USAGE}");
        return false;
    };
    let url = format!("http://localhost:{}", options.port);
    if options.seed_only {
        return seed_and_report(&url) && (!options.desktop || desktop(&url));
    }
    if !services_up(options.reset) {
        return false;
    }
    web_app();
    if !super::run("cargo", &["build", "-p", "tma-server"]) {
        return false;
    }
    let Some(mut server) = start_server(options.port) else {
        return false;
    };
    let ok = wait_healthy(&url) && seed_and_report(&url) && (!options.desktop || desktop(&url));
    if !ok {
        let _ = server.kill();
        return false;
    }
    println!("Server running at {url} (Ctrl+C stops it; `cargo xtask demo down` deletes the data).");
    server.wait().map(|s| s.success()).unwrap_or(false)
}

fn compose(args: &[&str]) -> bool {
    let mut all = vec!["compose", "-f", COMPOSE];
    all.extend(args);
    super::run("docker", &all)
}

fn services_up(reset: bool) -> bool {
    if reset && !compose(&["down", "-v"]) {
        return false;
    }
    compose(&["up", "-d", "--wait", "postgres", "redis", "rustfs"]) && compose(&["run", "--rm", "bucket"])
}

/// The server serves the web app from apps/tma-cloud-web/dist; build it once if trunk is there.
fn web_app() {
    let dir = Path::new("apps/tma-cloud-web");
    if dir.join("dist/index.html").is_file() {
        return;
    }
    let built = Command::new("trunk")
        .args(["build", "--release", "--cargo-profile", "wasm-release"])
        .current_dir(dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !built {
        println!("The web app is not built (needs trunk); the server will answer the API only.");
    }
}

fn start_server(port: u16) -> Option<Child> {
    let binary = Path::new("target/debug").join(if cfg!(windows) { "tma-server.exe" } else { "tma-server" });
    let backend = format!("http://localhost:{port}");
    let port = port.to_string();
    let result = Command::new(&binary)
        .args(["serve", "--with-worker"])
        .envs([
            ("APP_ENV", "development"),
            ("PORT", port.as_str()),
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
fn desktop(url: &str) -> bool {
    if !super::run("cargo", &["build", "-p", "tma-cloud"]) {
        return false;
    }
    let binary = Path::new("target/debug").join(if cfg!(windows) { "tma-cloud.exe" } else { "tma-cloud" });
    // Signed in as the first user here, so the app opens on its files with no typing.
    let token = runtime().and_then(|rt| rt.block_on(seed::session(url))).unwrap_or_default();
    match Command::new(&binary).env("TMA_CLOUD_DEMO", url).env("TMA_CLOUD_DEMO_TOKEN", &token).spawn() {
        Ok(_) => {
            println!("Desktop app opened as \"TMA Cloud Demo\" on {url}, signed in as {}.", seed::ACCOUNTS[0].2);
            true
        }
        Err(e) => {
            eprintln!("Cannot start {}: {e}", binary.display());
            false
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
        let options = parse(&args(&["--reset", "--port", "3200", "--desktop"])).map(|o| (o.reset, o.desktop, o.port));
        assert_eq!(options, Some((true, true, 3200)));
        assert!(parse(&args(&["--port"])).is_none());
        assert!(parse(&args(&["--bogus"])).is_none());
    }
}
