//! Files that programs make and never write: `touch`, `.gitkeep`, `__init__.py`.

use std::time::Duration;

use super::*;

pub(super) fn touch(core: &Core, path: &str) {
    let handle = core.create(path, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
}

/// As if that much time had passed since the empty files were used.
pub(super) fn later(core: &Core, by: Duration) {
    lock(&core.local_empty).values_mut().for_each(|empty| empty.used -= by);
    core.send_empties();
}

#[test]
fn a_file_that_stays_empty_is_sent() {
    let (mock, core, _d) = setup();
    touch(&core, "\\.gitkeep");
    later(&core, Duration::from_secs(5));
    assert!(names(&mock).is_empty(), "it may be written yet");
    // Someone looks at it, or is about to write it.
    core.close(&core.open("\\.gitkeep").unwrap());
    later(&core, Duration::from_secs(6));
    assert!(names(&mock).is_empty());
    later(&core, Duration::from_secs(5));
    assert_eq!(names(&mock), [".gitkeep"]);
    assert_eq!(core.children(&core.resolve("\\").unwrap().unwrap()).unwrap().len(), 1);
    // Written after all, it is that same file.
    save_again(&core, "\\.gitkeep", b"text", false);
    assert_eq!((names(&mock).len(), read(&core, "\\.gitkeep")), (1, b"text".to_vec()));
}

/// The drive closes right after a folder with empty files was copied to it.
#[test]
fn an_empty_file_outlives_the_drive() {
    for reachable in [true, false] {
        let (mock, core, dir) = setup();
        touch(&core, "\\__init__.py");
        mock.fail(!reachable);
        core.keep_all(Vec::new());
        mock.fail(false);
        Core::new(mock.clone(), dir.0.clone(), true).unwrap().retry_unsaved();
        assert_eq!(names(&mock), ["__init__.py"], "{reachable}");
    }
}

/// Someone else made a file of that name meanwhile, which has contents.
#[test]
fn an_empty_file_replaces_nothing() {
    let (mock, core, dir) = setup();
    touch(&core, "\\a.txt");
    let source = dir.0.join("source");
    std::fs::write(&source, b"theirs").unwrap();
    mock.upload(None, "a.txt", &source).unwrap();
    later(&core, Duration::from_secs(20));
    assert_eq!((names(&mock), read(&core, "\\a.txt")), (vec!["a.txt".to_string()], b"theirs".to_vec()));
}

/// An editor renamed the document away and is writing it anew: the server still has the old one.
#[test]
fn a_document_being_written_anew_is_not_emptied() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.docx", b"old");
    core.rename("\\a.docx", "\\~WRL0001.tmp").unwrap();
    touch(&core, "\\a.docx");
    later(&core, Duration::from_secs(20));
    assert_eq!(core.resolve("\\a.docx").unwrap().map(|node| node.size), Some(0), "it is still there");
    save_again(&core, "\\a.docx", b"new", false);
    assert_eq!((names(&mock), read(&core, "\\a.docx")), (vec!["a.docx".to_string()], b"new".to_vec()));
}

/// What is deleted, renamed or moved just as the empty files are being sent stays so.
#[test]
fn empty_files_go_nowhere_while_they_are_sent() {
    type Act = fn(&Core, &str);
    let acts: [(&str, usize, Act); 3] = [
        ("deleted", 0, |core, path| core.remove(path, &[]).unwrap()),
        ("renamed", 60, |core, path| core.rename(path, &path.replace(".py", ".txt")).unwrap()),
        ("moved", 60, |core, path| core.rename(path, &path.replace("\\from", "\\to")).unwrap()),
    ];
    for (done, left, act) in acts {
        let (mock, core, _d) = setup();
        core.create("\\from", true).unwrap();
        core.create("\\to", true).unwrap();
        let paths: Vec<String> = (0..60).map(|n| format!("\\from\\{n}.py")).collect();
        paths.iter().for_each(|path| touch(&core, path));
        std::thread::scope(|threads| {
            threads.spawn(|| later(&core, Duration::from_secs(20)));
            paths.iter().rev().for_each(|path| act(&core, path));
        });
        later(&core, Duration::from_secs(20));
        core.retry_unsaved();
        let folders = mock.list(None).unwrap();
        assert_eq!(folders.len(), 2, "{done}: nothing comes loose: {:?}", names(&mock));
        let inside: usize = folders.iter().map(|f| mock.list(Some(&f.id)).unwrap().len()).sum();
        assert_eq!(inside, left, "{done}");
        for path in &paths {
            assert!(core.resolve(path).unwrap().is_none(), "{path} was {done}");
        }
    }
}
