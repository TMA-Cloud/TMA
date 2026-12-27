//! `cargo xtask house`: the project's own rules, which rustfmt and Clippy do not
//! cover. AGENTS.md states them; this keeps them true.
//!
//! - No source file over `MAX_LINES` lines of code (tests, comments and blanks
//!   do not count). Split by concern instead.
//! - No block of `dupes::WINDOW` or more code lines copied between places, and
//!   no two functions with the same body (`functions::MIN_BODY` lines or more).
//! - No dependency a crate never names (`deps`).
//! - Interface colours only from `theme::Tokens`, corner radii from its `RADIUS_*`
//!   and text sizes on one scale; buttons and fades from `tma_ui::widgets`; no
//!   curly apostrophes.
//! - Release notes the wiki can read, and a file for the version being worked on
//!   (`changelog`).

mod changelog;
mod deps;
mod dupes;
mod functions;
mod lines;
mod text;

use std::path::{Path, PathBuf};

pub const MAX_LINES: usize = 400;

/// Where Rust code lives. Build output and test files are not ours to size.
const ROOTS: &[&str] = &["crates", "apps", "xtask"];

/// Interface code, where colours must come from the theme.
fn is_interface(path: &Path) -> bool {
    let p = path.to_string_lossy().replace('\\', "/");
    (p.starts_with("crates/tma-ui/") || p.starts_with("apps/")) && !p.ends_with("/theme.rs")
}

/// The shared controls, the one place that may use egui's bare ones.
fn is_widgets(path: &Path) -> bool {
    path.to_string_lossy().replace('\\', "/").starts_with("crates/tma-ui/src/widgets/")
}

/// What an interface line gets wrong about looks and feel.
fn looks(path: &Path, line: &lines::Line) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(colour) = text::raw_colour(line) {
        out.push(format!("{colour}…) is a literal colour; take it from theme::Tokens"));
    }
    if let Some(size) = text::odd_text_size(line) {
        out.push(format!("text size {size} is not on the scale; use the nearest of 12 13 14 16 18 20 24 28 32 40"));
    }
    if let Some(radius) = text::raw_radius(line) {
        out.push(format!("corner radius {radius} is a literal; use theme::RADIUS_XS to RADIUS_XL"));
    }
    if !is_widgets(path)
        && let Some(control) = text::bare_control(line)
    {
        out.push(format!("{control}…) is egui's own; use tma_ui::widgets, which answers hover, press and focus"));
    }
    out
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if path.is_dir() {
            // Integration tests and build output are exempt; `src`, `examples` and modules are not.
            if !matches!(name.as_str(), "target" | "tests" | "dist") {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") && name != "tests.rs" {
            out.push(path);
        }
    }
}

/// Every finding as `path:line: message`, in a stable order.
pub fn findings(root: &Path, ignore_literals: bool) -> Vec<String> {
    let mut paths = Vec::new();
    for dir in ROOTS {
        rust_files(&root.join(dir), &mut paths);
    }
    let mut out = Vec::new();
    let mut files = Vec::new();
    for path in paths {
        let Ok(source) = std::fs::read_to_string(&path) else { continue };
        let rel = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
        let code = lines::code_lines(&source);
        if code.len() > MAX_LINES {
            out.push(format!(
                "{}:1: {} lines of code, over the limit of {MAX_LINES}; split it by concern",
                rel.display(),
                code.len()
            ));
        }
        for line in &code {
            if is_interface(&rel) {
                let found = looks(&rel, line);
                out.extend(found.iter().map(|what| format!("{}:{}: {what}", rel.display(), line.number)));
            }
            if text::smart_apostrophe(line) {
                out.push(format!("{}:{}: use the ASCII apostrophe, not U+2019", rel.display(), line.number));
            }
        }
        files.push((rel, code));
    }
    for copy in dupes::find(&files, dupes::WINDOW, ignore_literals) {
        out.push(format!(
            "{}:{}: lines {}-{} are copied from {}:{}; share one function instead",
            copy.file.display(),
            copy.lines.0,
            copy.lines.0,
            copy.lines.1,
            copy.other_file.display(),
            copy.other_line
        ));
    }
    for twin in functions::find(&files) {
        out.push(format!(
            "{}:{}: fn {} has the same body as fn {} at {}:{}; call one from the other",
            twin.file.display(),
            twin.line,
            twin.name,
            twin.other_name,
            twin.other_file.display(),
            twin.other_line
        ));
    }
    for (manifest, name) in members(root).iter().flat_map(|m| deps::unused(m)) {
        let rel = manifest.strip_prefix(root).unwrap_or(&manifest).display().to_string();
        out.push(format!("{rel}:1: dependency {name} is never used; remove it, or list it under [package.metadata.cargo-machete] ignored"));
    }
    out.extend(changelog::findings(root));
    out
}

/// Every workspace member: each crate under `crates/` and `apps/`, and xtask.
fn members(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![root.join("xtask")];
    for dir in ["crates", "apps"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else { continue };
        let mut found: Vec<PathBuf> =
            entries.flatten().map(|e| e.path()).filter(|p| p.join("Cargo.toml").is_file()).collect();
        found.sort();
        out.extend(found);
    }
    out
}

/// The largest files by lines of code, to see what is close to the limit.
pub fn sizes(root: &Path, count: usize) {
    let mut paths = Vec::new();
    for dir in ROOTS {
        rust_files(&root.join(dir), &mut paths);
    }
    let mut sized: Vec<(usize, usize, PathBuf)> = paths
        .into_iter()
        .filter_map(|p| {
            let source = std::fs::read_to_string(&p).ok()?;
            Some((lines::real_lines(&source), source.lines().count(), p))
        })
        .collect();
    sized.sort_by(|a, b| b.cmp(a));
    for (code, total, path) in sized.into_iter().take(count) {
        println!("{code:>5} code {total:>5} total  {}", path.strip_prefix(root).unwrap_or(&path).display());
    }
}

/// Print the findings; true when there are none.
pub fn check(root: &Path, ignore_literals: bool) -> bool {
    let found = findings(root, ignore_literals);
    for finding in &found {
        println!("{finding}");
    }
    if found.is_empty() {
        println!("house rules: ok");
    } else {
        println!("house rules: {} finding(s)", found.len());
    }
    found.is_empty()
}
