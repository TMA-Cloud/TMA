//! What someone else did to a file or folder in the meantime, which the drive has not heard of.

use super::*;

pub(super) fn put(mock: &Mock, id: &str, parent: Option<&str>, name: &str, folder: bool, data: &[u8]) {
    mock.items.lock().unwrap().insert(id.into(), (parent.map(String::from), name.into(), folder, data.to_vec()));
}

/// The name says nothing about what was here before: a new file is a new file.
#[test]
fn a_file_renamed_elsewhere_is_not_saved_into() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"one");
    let id = mock.find(None, "a.txt").unwrap();
    mock.rename(&id, "b.txt").unwrap();
    save(&core, "\\a.txt", b"another");
    assert_eq!(mock.bytes(&id), b"one");
    assert_eq!(names(&mock), ["a.txt", "b.txt"]);
    // Nor through an editor's temporary copy, or by a rename.
    mock.rename(&mock.find(None, "a.txt").unwrap(), "c.txt").unwrap();
    save(&core, "\\~WRD0001.tmp", b"third");
    core.rename("\\~WRD0001.tmp", "\\a.txt").unwrap();
    let third = mock.find(None, "a.txt").unwrap();
    mock.rename(&third, "d.txt").unwrap();
    save(&core, "\\new.txt", b"fourth");
    core.rename("\\new.txt", "\\a.txt").unwrap();
    assert_eq!(mock.bytes(&third), b"third");
    assert_eq!(names(&mock), ["a.txt", "b.txt", "c.txt", "d.txt"]);
}

#[test]
fn a_folder_moved_elsewhere_is_made_anew() {
    let (mock, core, _d) = setup();
    core.create("\\Docs", true).unwrap();
    let old = mock.find(None, "Docs").unwrap();
    mock.rename(&old, "Archive").unwrap();
    let new = core.create("\\Docs", true).unwrap();
    assert_ne!(new.node().id, Some(old));
    assert_eq!(names(&mock), ["Archive", "Docs"]);
}

/// A file of that name that no program here has opened: nobody meant to replace it.
#[test]
fn a_file_nobody_here_opened_is_kept_beside_the_new_one() {
    let (mock, core, _d) = setup();
    put(&mock, "theirs", None, "Äpfel.txt", false, b"theirs");
    save(&core, "\\äpfel.txt", b"mine");
    assert_eq!(mock.bytes("theirs"), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine"[..]));
    // Read first, it is replaced.
    assert_eq!(read(&core, "\\ÄPFEL.txt"), b"theirs");
    save(&core, "\\äpfel.txt", b"edited");
    assert_eq!(mock.bytes("theirs"), b"edited");
}

/// "Äpfel" and "äpfel" are one name for lookups too, and "Apfel" is another.
#[test]
fn names_are_compared_as_the_server_does() {
    let (mock, core, _d) = setup();
    put(&mock, "a", None, "Äpfel", true, b"");
    assert_eq!(core.resolve("\\äpfel").unwrap().and_then(|n| n.id).as_deref(), Some("a"));
    assert!(core.resolve("\\apfel").unwrap().is_none());
    // Made here again, it is the same folder.
    assert_eq!(core.create("\\äpfel", true).unwrap().node().id.as_deref(), Some("a"));
}

/// A search indexer reads the newer version; the editor still works on the older one.
#[test]
fn a_program_saves_from_the_version_it_opened_itself() {
    let (mock, core, _d) = setup();
    put(&mock, "doc", None, "a.docx", false, b"v1");
    let (editor, indexer) = (7, 8);
    core.close(&core.open_by("\\a.docx", editor).unwrap());
    someone_else_saves(&mock, "doc", b"theirs");
    core.invalidate_all();
    core.close(&core.open_by("\\a.docx", indexer).unwrap());
    save(&core, "\\~WRD0001.tmp", b"mine");
    core.rename_by("\\~WRD0001.tmp", "\\a.docx", editor, true).unwrap();
    assert_eq!(mock.bytes("doc"), b"theirs");
    assert_eq!(conflicted_copy(&mock).as_deref(), Some(&b"mine"[..]));
}

/// The editor's document was moved with its folder: its version goes along.
#[test]
fn a_moved_document_is_still_checked() {
    let (mock, core, _d) = setup();
    put(&mock, "dir", None, "Work", true, b"");
    put(&mock, "doc", Some("dir"), "a.docx", false, b"v1");
    core.close(&core.open("\\Work\\a.docx").unwrap());
    core.rename("\\Work", "\\Job").unwrap();
    save(&core, "\\Job\\~WRD0001.tmp", b"mine");
    core.rename("\\Job\\~WRD0001.tmp", "\\Job\\a.docx").unwrap();
    assert_eq!(mock.bytes("doc"), b"mine", "nobody else changed it");
    assert_eq!(mock.list(Some("dir")).unwrap().len(), 1);
}

/// A name this system can't show, or one that came since: the folder is not empty.
#[test]
fn a_folder_that_is_not_empty_is_not_deleted() {
    let mock = Arc::new(Mock::default());
    let dir = tempdir::Dir::new();
    let core = Core::new(mock.clone(), dir.0.clone(), false).unwrap();
    put(&mock, "dir", None, "Dir", true, b"");
    let folder = core.open("\\Dir").unwrap();
    assert!(core.children(&folder.node()).unwrap().is_empty());
    put(&mock, "q", Some("dir"), "tab\there.txt", false, b"q");
    core.invalidate_all();
    assert!(core.children(&folder.node()).unwrap().is_empty(), "not shown");
    assert_eq!(core.can_delete(&folder), Err(FsError::NotEmpty));
    // Nor by renaming another folder over it.
    core.create("\\Other", true).unwrap();
    assert_eq!(core.rename("\\Other", "\\Dir"), Err(FsError::NotEmpty));
    assert_eq!(names(&mock), ["Dir", "Other"]);
}

#[test]
fn a_rename_that_may_not_replace_does_not() {
    let (mock, core, _d) = setup();
    save(&core, "\\new.txt", b"new");
    core.resolve("\\old.txt").unwrap();
    put(&mock, "old", None, "old.txt", false, b"old");
    assert_eq!(core.rename_by("\\new.txt", "\\old.txt", 0, false), Err(FsError::Exists));
    assert_eq!(mock.bytes("old"), b"old");
    core.rename_by("\\new.txt", "\\free.txt", 0, false).unwrap();
    assert_eq!(names(&mock), ["free.txt", "old.txt"]);
}

/// A listing asked for before a change arrives after it.
#[test]
fn a_listing_from_before_a_change_is_not_kept() {
    let (mock, core, _d) = setup();
    let core = Arc::new(core);
    let (server, changed) = (mock.clone(), core.clone());
    *mock.listed.lock().unwrap() = Some(Box::new(move || {
        put(&server, "x", None, "x.txt", false, b"x");
        changed.invalidate(crate::paths::ROOT);
    }));
    assert!(core.resolve("\\x.txt").unwrap().is_none());
    assert!(core.resolve("\\x.txt").unwrap().is_some());
}

/// The drive goes through many folders by itself, while a program waits for one of them.
#[test]
fn a_listing_is_kept_unless_that_folder_changed_meanwhile() {
    type Change = fn(&Core);
    let changes: [(Change, bool); 5] = [
        (|core| core.invalidate("\\B"), true),
        (|core| core.invalidate("\\A\\C"), true),
        (|core| core.invalidate("\\a"), false),
        (|core| core.invalidate_all(), false),
        (|core| core.rename("\\B", "\\A").unwrap(), false),
    ];
    for (n, (change, is_kept)) in changes.into_iter().enumerate() {
        let (mock, core, _d) = setup();
        let core = Arc::new(core);
        for dir in ["\\A", "\\B"] {
            core.create(dir, true).unwrap();
        }
        let folder = core.resolve("\\A").unwrap().unwrap();
        let changed = core.clone();
        *mock.listed.lock().unwrap() = Some(Box::new(move || change(&changed)));
        core.children(&folder).unwrap();
        mock.list_fails.store(true, Ordering::Relaxed);
        assert_eq!(core.children(&folder).is_ok(), is_kept, "change {n}");
    }
}

/// `ls -l`, `find` and `make` look at every file by itself.
#[test]
fn files_of_a_big_folder_are_looked_up_quickly() {
    let (mock, core, _d) = setup();
    (0..4000).for_each(|n| put(&mock, &format!("id{n}"), None, &format!("{n}.txt"), false, b"x"));
    core.resolve("\\0.txt").unwrap();
    let started = std::time::Instant::now();
    (0..4000).for_each(|n| assert!(core.resolve(&format!("\\{n}.txt")).unwrap().is_some()));
    let took = started.elapsed();
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
}
