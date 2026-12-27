//! The release notes in `changelog/`: one Markdown file per version, and `index.json`, which
//! lists the released ones. The wiki reads both from `main`, so a mistake here shows there.

use std::collections::BTreeSet;
use std::path::Path;

const GROUPS: &[&str] = &["Changed", "Added", "Removed", "Fixed"];

type Version = (u64, u64, u64);

fn parse_version(text: &str) -> Option<Version> {
    let mut parts = text.split('.').map(|p| p.parse().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// What is wrong with the notes of `version`, as `line: message`.
fn file_problems(version: &str, text: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Releases before 4.0.0 list their changes without groups.
    let mut needs_group = parse_version(version).is_none_or(|v| v >= (4, 0, 0));
    let mut group: Option<usize> = None;
    let mut entries = 1;
    if text.lines().next() != Some(&format!("# {version}")) {
        out.push(format!("1: the first line must be \"# {version}\""));
    }
    for (line, number) in text.lines().zip(1..).skip(1) {
        let mut problem = |what: String| out.push(format!("{number}: {what}"));
        if let Some(name) = line.strip_prefix("## ") {
            let place = GROUPS.iter().position(|g| *g == name);
            if place.is_none() || place <= group {
                problem(format!("\"{name}\" is unknown, repeated or out of order; use {}", GROUPS.join(", ")));
            }
            if entries == 0 {
                problem("the group above has no entries".into());
            }
            (group, entries, needs_group) = (place, 0, false);
        } else if line.starts_with("- ") {
            entries += 1;
            if needs_group {
                problem("an entry must be in a group, such as \"## Fixed\"".into());
            }
        } else if !line.is_empty() && !line.starts_with("> ") {
            problem("an entry is one line starting with \"- \", however long".into());
        }
    }
    if entries == 0 {
        out.push(format!("{}: the last group has no entries", text.lines().count()));
    }
    out
}

/// The released versions of `index.json`, newest first, or what is wrong with it.
fn released(json: &str) -> Result<Vec<String>, String> {
    let index: serde_json::Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let rows = index["versions"].as_array().ok_or("it has no \"versions\" list")?;
    let mut names: Vec<String> = Vec::new();
    let mut last: Option<Version> = None;
    for row in rows {
        let name = row["version"].as_str().unwrap_or_default();
        let version = parse_version(name).ok_or(format!("\"{name}\" is not a version such as 4.0.8"))?;
        let date = row["date"].as_str().unwrap_or_default();
        if date.parse::<jiff::civil::Date>().ok().is_none_or(|day| day.to_string() != date) {
            return Err(format!("{name} needs its release day as \"date\", such as 2026-12-22"));
        }
        if last.is_some_and(|l| l <= version) {
            return Err(format!("{name} is not older than the version above it"));
        }
        last = Some(version);
        names.push(name.into());
    }
    Ok(names)
}

/// What is wrong between the versions listed, the files there are, and the version being worked on.
fn set_problems(current: &str, released: &[String], files: &BTreeSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    if released.iter().any(|r| r == current) {
        out.push(format!("index.json lists {current} as released, so raise the version in Cargo.toml"));
    }
    let newest = released.first().and_then(|v| parse_version(v));
    if parse_version(current).is_some_and(|c| newest.is_some_and(|n| c < n)) {
        out.push(format!("Cargo.toml says {current}, which is older than the newest release in index.json"));
    }
    for version in released.iter().map(String::as_str).chain([current]).filter(|v| !files.contains(*v)) {
        out.push(format!("{version}.md is missing"));
    }
    for file in files.iter().filter(|f| *f != current && !released.contains(f)) {
        out.push(format!("{file}.md is neither the version in Cargo.toml nor in index.json"));
    }
    out
}

/// Every finding about `changelog/` as `path:line: message`.
pub fn findings(root: &Path) -> Vec<String> {
    let dir = root.join("changelog");
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    let manifest = read(&root.join("Cargo.toml"));
    let current = manifest.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).unwrap_or_default();
    let files: BTreeSet<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".md")?.to_string()))
        .filter(|name| name != "README")
        .collect();

    let mut out: Vec<String> = match released(&read(&dir.join("index.json"))) {
        Ok(released) => set_problems(current, &released, &files),
        Err(what) => vec![format!("index.json: {what}")],
    };
    out.iter_mut().for_each(|what| *what = format!("changelog:1: {what}"));
    for file in &files {
        let problems = file_problems(file, &read(&dir.join(format!("{file}.md"))));
        out.extend(problems.iter().map(|what| format!("changelog/{file}.md:{what}")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(rows: &str) -> Result<Vec<String>, String> {
        released(&format!("{{\"versions\": [{rows}]}}"))
    }

    #[test]
    fn the_index_lists_releases_newest_first_with_their_day() {
        let new = r#"{"version": "4.0.10", "date": "2026-12-22"}"#;
        let old = r#"{"version": "4.0.9", "date": "2026-11-14"}"#;
        assert_eq!(index(&format!("{new},{old}")), Ok(vec!["4.0.10".into(), "4.0.9".into()]));
        assert!(index(&format!("{old},{new}")).is_err());
        assert!(index(r#"{"version": "4.0.9"}"#).is_err());
        assert!(index(r#"{"version": "4.0.9", "date": "2026-13-14"}"#).is_err());
        assert!(index(r#"{"version": "4.0", "date": "2026-11-14"}"#).is_err());
        assert!(released("{").is_err());
    }

    #[test]
    fn a_release_must_be_followed_by_the_next_version() {
        let files = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<BTreeSet<_>>();
        let out = ["4.0.7".to_string()];
        assert!(set_problems("4.0.8", &out, &files(&["4.0.7", "4.0.8"])).is_empty());
        // Listed as released, but the version was not raised.
        assert_eq!(set_problems("4.0.7", &out, &files(&["4.0.7"])).len(), 1);
        // Raised, but the new file or the row in the index was forgotten.
        assert_eq!(set_problems("4.0.8", &out, &files(&["4.0.7"])).len(), 1);
        assert_eq!(set_problems("4.0.9", &out, &files(&["4.0.7", "4.0.8", "4.0.9"])).len(), 1);
        assert_eq!(set_problems("4.0.6", &out, &files(&["4.0.6", "4.0.7"])).len(), 1);
    }

    #[test]
    fn notes_are_one_line_entries_in_ordered_groups() {
        let problems = |text: &str| file_problems("4.0.8", text).len();
        assert_eq!(problems("# 4.0.8\n"), 0, "a version just started has no notes yet");
        assert_eq!(problems("# 4.0.8\n\n> Read this.\n\n## Changed\n\n- One\n\n## Fixed\n\n- Two\n"), 0);
        assert_eq!(problems("# 4.0.7\n"), 1);
        assert_eq!(problems(""), 1);
        assert_eq!(problems("# 4.0.8\n\n## Fixed\n\n- One\n\n## Changed\n\n- Two\n"), 1);
        assert_eq!(problems("# 4.0.8\n\n## Improved\n\n- One\n"), 1);
        assert_eq!(problems("# 4.0.8\n\n## Fixed\n\n- One that goes\n  on\n"), 1);
        assert_eq!(problems("# 4.0.8\n\n- One\n"), 1);
        assert_eq!(problems("# 4.0.8\n\n## Fixed\n"), 1);
        assert!(file_problems("3.1.7", "# 3.1.7\n\n- One\n").is_empty());
    }
}
