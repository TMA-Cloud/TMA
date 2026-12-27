//! The last test to start: every route the server registers must have given
//! some other test a good answer, so a new endpoint cannot arrive untested.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use crate::harness::{answered_routes, required, servers_running};

/// Where each file's routes are mounted, as `routes::router` nests them.
const MOUNTED: [(&str, &str); 11] = [
    ("mod.rs", ""),
    ("admin/mod.rs", "/api/user"),
    ("auth/mod.rs", "/api"),
    ("files/mod.rs", "/api/files"),
    ("meta.rs", "/api"),
    ("mfa.rs", "/api"),
    ("office.rs", ""),
    ("onlyoffice/mod.rs", "/api/onlyoffice"),
    ("public_share.rs", "/s"),
    ("sessions.rs", "/api"),
    ("subusers.rs", "/api/user"),
];

fn sources(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.path().is_dir() { sources(&entry.path(), out) } else { out.push(entry.path()) }
    }
}

/// The `("/path", get(..).post(..))` of each `.route(` call, as "GET /path".
fn routes_in(source: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for call in source.split(".route(").skip(1) {
        let mut depth = 1;
        let end = call.find(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth == 0
        });
        let call = &call[..end.unwrap()];
        let path = call.split('"').nth(1).unwrap();
        let handlers = call.split_once(',').unwrap().1;
        for method in ["get", "post", "put", "delete", "options"] {
            let called = format!("{method}(");
            let starts = |at: usize| !handlers[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == ':');
            if handlers.match_indices(&called).any(|(at, _)| starts(at)) {
                found.push((method.to_uppercase(), path.to_string()));
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_is_tested() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
    let mut files = Vec::new();
    sources(&root, &mut files);
    let mut registered = BTreeSet::new();
    for file in files {
        let name = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        for (method, path) in routes_in(&std::fs::read_to_string(&file).unwrap()) {
            let mounted = MOUNTED.iter().find(|(f, _)| *f == name);
            let mut prefix = mounted.unwrap_or_else(|| panic!("add {name} to MOUNTED")).1;
            if name == "meta.rs" && path != "/signup-status" {
                prefix = "/api/version";
            }
            registered.insert(format!("{method} {prefix}{path}").trim_end_matches('/').to_string());
        }
    }
    assert!(registered.len() > 80, "found only {} routes; did the way they are registered change?", registered.len());
    if !required() {
        eprintln!("skipped: the routes are compared only with TMA_TEST_REQUIRED set, in a run of the whole suite");
        return;
    }
    // Tests start in order of name, so by now all of the others have; let them finish.
    let mut quiet = 0;
    while quiet < 20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        quiet = if servers_running() == 0 { quiet + 1 } else { 0 };
    }
    let answered = answered_routes();
    let untested: Vec<&String> = registered.difference(&answered).collect();
    assert!(untested.is_empty(), "no end-to-end test gets a good answer from: {untested:#?}");
}
