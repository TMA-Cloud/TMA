//! Drives on real Cloud Files folders, with their file operations made by another process:
//! Windows never calls the engine for its own.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::cloud::Cloud;
use crate::cloud_files::{self, Mounted, cfapi, local};
use crate::core::Core;
use crate::core::tests::tempdir::Dir;

const AS_PROGRAM: &str = "TMA_DRIVE_PROGRAM";

/// Another process that opens, saves and renames files as it is told, a line each.
pub struct Program {
    child: Child,
    pipes: Mutex<(ChildStdin, BufReader<ChildStdout>)>,
}

impl Program {
    pub fn start() -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cloud_files::tests::real::as_a_program", "--nocapture", "--test-threads=1"])
            .env(AS_PROGRAM, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pipes = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
        Self { child, pipes: Mutex::new(pipes) }
    }

    pub fn tell(&self, line: &[&str]) -> Result<String, String> {
        let mut pipes = self.pipes.lock().unwrap();
        writeln!(pipes.0, "{}", line.join("\t")).unwrap();
        let mut answer = String::new();
        loop {
            answer.clear();
            assert!(pipes.1.read_line(&mut answer).unwrap() > 0, "the program is gone: {line:?}");
            // The test harness it runs in prints lines of its own.
            if let Some(at) = answer.find('@') {
                let text = answer[at + 1..].trim_end();
                return match text.strip_prefix("ok") {
                    Some(said) => Ok(said.replace('\u{1}', "\n")),
                    None => Err(text.into()),
                };
            }
        }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

type Open = BTreeMap<String, std::fs::File>;

fn tree(dir: &Path, below: &str, all: &mut String) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)?.flatten() {
        let name = format!("{below}{}", item.file_name().to_string_lossy());
        if item.path().is_dir() {
            all.push_str(&format!("{name}\u{2}\u{1}"));
            tree(&item.path(), &format!("{name}\\"), all)?;
        } else {
            all.push_str(&format!("{name}\u{3}{}\u{1}", std::fs::read_to_string(item.path())?));
        }
    }
    Ok(())
}

/// Save `text` in a document the way one kind of program does; says what it held before.
fn save(at: &Path, text: &str, how: &str, open: Option<&mut std::fs::File>) -> std::io::Result<String> {
    if let Some(file) = open {
        let mut before = String::new();
        file.seek(SeekFrom::Start(0))?;
        file.read_to_string(&mut before)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(text.as_bytes())?;
        file.set_len(text.len() as u64)?;
        return Ok(before);
    }
    let before = std::fs::read_to_string(at)?;
    let beside = |name: &str| at.with_file_name(name);
    let name = at.file_name().unwrap_or_default().to_string_lossy().into_owned();
    match how {
        "append" => std::fs::OpenOptions::new().append(true).open(at)?.write_all(text.as_bytes())?,
        "temp" => {
            let temp = beside(&format!("{name}.tmp"));
            std::fs::write(&temp, text)?;
            std::fs::rename(&temp, at).inspect_err(|_| drop(std::fs::remove_file(&temp)))?;
        }
        "word" => {
            let (new, old) = (beside("~WRD0000.tmp"), beside("~WRL0001.tmp"));
            std::fs::write(&new, text)?;
            std::fs::rename(at, &old).inspect_err(|_| drop(std::fs::remove_file(&new)))?;
            std::fs::rename(&new, at)?;
            std::fs::remove_file(&old)?;
        }
        "backup" => {
            let old = beside(&format!("{name}~"));
            std::fs::rename(at, &old)?;
            std::fs::write(at, text)?;
            std::fs::remove_file(&old)?;
        }
        "anew" => {
            std::fs::remove_file(at)?;
            std::fs::write(at, text)?;
        }
        _ => {
            let mut file = std::fs::OpenOptions::new().write(true).open(at)?;
            file.write_all(text.as_bytes())?;
            file.set_len(text.len() as u64)?;
        }
    }
    Ok(before)
}

fn obey(line: &str, open: &mut Open) -> std::io::Result<String> {
    let words: Vec<&str> = line.split('\t').collect();
    let at = PathBuf::from(words.get(1).copied().unwrap_or_default());
    let text = words.get(2).copied().unwrap_or_default();
    match words[0] {
        "write" => std::fs::write(at, text)?,
        "edit" => {
            let mut file = std::fs::OpenOptions::new().write(true).open(at)?;
            file.write_all(text.as_bytes())?;
            file.set_len(text.len() as u64)?;
        }
        "append" => std::fs::OpenOptions::new().append(true).open(at)?.write_all(text.as_bytes())?,
        "move" => std::fs::rename(at, text)?,
        "rm" => std::fs::remove_file(at)?,
        "rmdir" => std::fs::remove_dir_all(at)?,
        "mkdir" => std::fs::create_dir(at)?,
        "read" => return std::fs::read_to_string(at),
        "list" => return Ok(std::fs::read_dir(at)?.count().to_string()),
        // The text before it, which the program knows it replaces.
        "save" => return save(&at, text, words[3], open.get_mut(words[1])),
        "open" => {
            // As programs keep a document: nobody may delete it.
            let file = std::fs::OpenOptions::new().read(true).write(true).share_mode(3).open(at)?;
            open.insert(words[1].into(), file);
        }
        "put" => {
            let file = open.get_mut(words[1]).ok_or(std::io::ErrorKind::NotFound)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(text.as_bytes())?;
            file.set_len(text.len() as u64)?;
        }
        "close" => drop(open.remove(words[1])),
        "attrib" => {
            Command::new("attrib").args(text.split(' ')).arg(at).stdout(Stdio::null()).status()?;
        }
        "tree" => {
            let mut all = String::new();
            tree(&at, "", &mut all)?;
            return Ok(all);
        }
        other => return Err(std::io::Error::other(format!("cannot {other}"))),
    }
    Ok(String::new())
}

/// Run as another process by `Program`; a test of nothing otherwise.
#[test]
fn as_a_program() {
    if std::env::var_os(AS_PROGRAM).is_none() {
        return;
    }
    let mut open = Open::new();
    for line in std::io::stdin().lines() {
        match obey(&line.unwrap(), &mut open) {
            Ok(said) => println!("@ok{}", said.replace('\n', "\u{1}")),
            Err(err) => println!("@{err}"),
        }
    }
}

/// Whether this Windows lets a folder be registered at all, asked without the engine.
fn usable() -> bool {
    static USABLE: OnceLock<bool> = OnceLock::new();
    *USABLE.get_or_init(|| {
        let folder = Dir::new();
        let id = format!("TMACloud!{}!probe-{}", cfapi::current_user_sid().unwrap(), std::process::id());
        let spec = cfapi::RootSpec {
            id: &id,
            folder: &folder.0,
            display_name: "TMA probe",
            icon: "C:\\Windows\\explorer.exe,0",
            version: "1",
        };
        // Windows sometimes fails at one while it registers another.
        let again = |done: &dyn Fn() -> bool| {
            (0..10).any(|tries| {
                nap(tries * 200);
                done()
            })
        };
        let _turn = turn();
        let registered = cfapi::is_supported() && again(&|| cfapi::register(&spec).is_ok());
        let _ = registered && again(&|| cfapi::unregister(&id).is_ok());
        assert!(registered || std::env::var_os("TMA_TEST_REQUIRED").is_none(), "no Cloud Files folder can be made");
        registered
    })
}

/// Windows' own library aborts the process now and then when several register at once.
fn turn() -> Option<std::fs::File> {
    let turn = std::fs::File::create(std::env::temp_dir().join("tma-drive-test-turn")).ok()?;
    turn.lock().ok()?;
    Some(turn)
}

/// A drive on a real folder, unregistered and removed at the end.
pub struct Drive {
    pub cloud: Arc<Cloud>,
    pub mounted: Option<Mounted>,
    pub program: Program,
    dir: Dir,
}

impl Drive {
    /// `None` where Windows allows no such folder. `items` are files as (path, text).
    pub fn new(items: &[(&str, &str)]) -> Option<Self> {
        let _ = env_logger::builder().is_test(true).format_timestamp_millis().try_init();
        if !usable() {
            println!("skipped: no Cloud Files folder can be made here");
            return None;
        }
        let mut dir = Dir::new();
        // As the drive spells its folder: GitHub's machines name their temporary one `RUNNER~1`.
        dir.0 = cfapi::long_name(&dir.0);
        let cloud = Cloud::new(format!("test-{}", uuid::Uuid::new_v4().simple()));
        for (path, text) in items {
            let (folder, name) = path.rsplit_once('\\').unwrap_or(("", path));
            let mut at = String::new();
            for part in folder.split('\\').filter(|p| !p.is_empty()) {
                let whole = if at.is_empty() { part.to_string() } else { format!("{at}\\{part}") };
                if cloud.id(&whole).is_none() {
                    cloud.make(&at, part, None);
                }
                at = whole;
            }
            cloud.make(folder, name, Some(text));
        }
        let mut drive = Self { cloud, mounted: None, program: Program::start(), dir };
        drive.start();
        Some(drive)
    }

    /// Close the app and start it again.
    pub fn restart(&mut self) {
        self.mounted = None;
        self.start();
    }

    pub fn start(&mut self) {
        self.start_at(&self.at(""));
    }

    /// Start with the drive's folder spelled as `folder`.
    pub fn start_at(&mut self, folder: &Path) {
        let core = Arc::new(Core::new(self.cloud.clone(), self.dir.0.join("staging"), true).unwrap());
        self.cloud.drive(&core);
        let _turn = turn();
        let mount = || cloud_files::mount(core.clone(), "TMA Drive Test", folder.to_str());
        // Windows sometimes fails to register one while it registers another.
        let mut mounted = mount();
        for tries in 1..6 {
            mounted = mounted.or_else(|_| {
                nap(tries * 500);
                mount()
            });
        }
        self.mounted = Some(mounted.unwrap());
    }

    pub fn at(&self, path: &str) -> PathBuf {
        let root = self.dir.0.join("drive");
        if path.is_empty() { root } else { root.join(path) }
    }

    /// Have the program do `what` with a path of the drive.
    pub fn tell(&self, what: &str, path: &str, more: &str) -> Result<String, String> {
        self.program.tell(&[what, self.at(path).to_str().unwrap(), more])
    }

    pub fn go(&self, what: &str, path: &str, more: &str) -> String {
        self.tell(what, path, more).map_err(|e| format!("{what} {path}: {e}")).unwrap()
    }

    pub fn move_to(&self, from: &str, to: &str) -> Result<String, String> {
        self.tell("move", from, self.at(to).to_str().unwrap())
    }

    pub fn moves(&self, from: &str, to: &str) {
        self.move_to(from, to).map_err(|e| format!("move {from} to {to}: {e}")).unwrap();
    }

    /// Everything here as a program sees it, contents by path; `None` for a folder.
    pub fn tree(&self) -> Result<BTreeMap<String, Option<String>>, String> {
        let all = self.tell("tree", "", "")?;
        let item = |line: &str| match line.split_once('\u{3}') {
            Some((path, text)) => (path.to_string(), Some(text.to_string())),
            None => (line.trim_end_matches('\u{2}').to_string(), None),
        };
        Ok(all.split('\n').filter(|l| !l.is_empty()).map(item).collect())
    }

    pub fn stamp(&self, path: &str) -> Option<String> {
        local::stamp(&self.at(path)).map(|s| s.id)
    }

    pub fn stamp_version(&self, path: &str) -> Option<i64> {
        local::stamp(&self.at(path)).map(|s| s.version)
    }

    pub fn state(&self, path: &str) -> cfapi::State {
        cfapi::state(&self.at(path)).unwrap().unwrap()
    }

    /// Whether the file is a placeholder with nothing left to send.
    pub fn is_synced(&self, path: &str) -> bool {
        cfapi::state(&self.at(path)).is_ok_and(|s| s.is_some_and(|s| s.in_sync && s.changed == 0))
    }

    /// The names of both sides once they agree, contents and all, and stay so.
    pub fn agree(&self) -> BTreeMap<String, Option<String>> {
        let mut last = String::new();
        let mut since = Instant::now();
        let started = Instant::now();
        loop {
            assert!(started.elapsed() < Duration::from_secs(90), "the two sides never agree:\n{last}");
            let (here, there) = (self.tree(), self.cloud.tree());
            if here.as_ref() == Ok(&there) {
                // Long enough for a pending delete or upload to show.
                if since.elapsed() >= Duration::from_secs(6) {
                    return there;
                }
            } else {
                since = Instant::now();
            }
            let synced: Vec<_> = there.keys().filter(|path| !self.is_synced(path)).collect();
            let log = self.cloud.log();
            last = format!("here {here:?}\nthere {there:?}\nnot marked synced {synced:?}\nlog {log:?}");
            nap(250);
        }
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        if let Some(mounted) = self.mounted.take()
            && let Err(err) = mounted.forget()
        {
            eprintln!("unregister: {err}");
        }
        // A packaged program is not shown its folders, so they are not found by looking.
        let _ = cfapi::unregister(&format!("TMACloud!{}!{}", cfapi::current_user_sid().unwrap(), self.cloud.account));
    }
}

pub fn nap(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

pub fn until(what: &str, seconds: u64, holds: impl Fn() -> bool) {
    let started = Instant::now();
    while !holds() {
        assert!(started.elapsed() < Duration::from_secs(seconds), "{what}");
        nap(50);
    }
}
