//! New files the server has not taken yet, or never got.

use super::*;

/// A new file the server refused: kept here, and sent again later.
pub(super) fn refused(core: &Core, mock: &Mock, path: &str, data: &[u8]) {
    mock.fail(true);
    save(core, path, data);
    mock.fail(false);
}

pub(super) fn append(core: &Core, path: &str, data: &[u8]) {
    let h = core.open(path).or_else(|_| core.create(path, false)).unwrap();
    core.write(&h, 0, data, true, false).unwrap();
    core.cleanup(&h);
    core.close(&h);
}

fn folder(core: &Core, path: &str) -> FsResult<()> {
    core.can_delete(&core.open(path).unwrap())
}

#[test]
fn a_folder_with_a_kept_save_is_not_empty() {
    let (mock, core, _d) = setup();
    core.create("\\Dir", true).unwrap();
    refused(&core, &mock, "\\Dir\\a.txt", b"mine");
    assert_eq!(folder(&core, "\\Dir"), Err(FsError::NotEmpty));
    core.retry_unsaved();
    assert!(mock.find(mock.find(None, "Dir").as_deref(), "a.txt").is_some());
    delete(&core, "\\Dir\\a.txt");
    assert_eq!(folder(&core, "\\Dir"), Ok(()));
}

/// `>>` right after a save that failed: all of the file is saved in the end, also after a restart.
#[test]
fn a_kept_new_file_can_be_added_to() {
    for restart in [false, true] {
        let (mock, core, dir) = setup();
        refused(&core, &mock, "\\a.txt", b"one ");
        let core = if restart { Core::new(mock.clone(), dir.0.clone(), true).unwrap() } else { core };
        append(&core, "\\a.txt", b"two");
        core.retry_unsaved();
        assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".into()], 0), "restart: {restart}");
        assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"one two");
    }
}

/// It goes up between the moment a program opens it and the moment that writes to it.
#[test]
fn a_kept_new_file_sent_while_it_is_open_stays_whole() {
    let (mock, core, _d) = setup();
    refused(&core, &mock, "\\a.txt", b"one ");
    let h = core.open("\\a.txt").unwrap();
    core.retry_unsaved();
    core.write(&h, 0, b"two", true, false).unwrap();
    core.cleanup(&h);
    core.close(&h);
    assert_eq!(names(&mock), ["a.txt"]);
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"one two");
}

#[test]
fn a_kept_new_file_is_there_like_any_other() {
    let (mock, core, dir) = setup();
    save(&core, "\\there.txt", b"old");
    refused(&core, &mock, "\\a.txt", b"mine");
    let node = core.resolve("\\a.txt").unwrap().unwrap();
    assert_eq!((node.id, node.size), (None, 4));
    // Looking at it changes nothing.
    let h = core.open("\\a.txt").unwrap();
    let mut buf = [0; 8];
    assert_eq!((core.read(&h, 0, &mut buf), &buf[..4]), (Ok(4), &b"mine"[..]));
    core.cleanup(&h);
    core.close(&h);
    assert_eq!((names(&mock), kept(&dir)), (vec!["there.txt".into()], 1));
    core.rename("\\a.txt", "\\b.txt").unwrap();
    assert!(core.resolve("\\a.txt").unwrap().is_none());
    // Over a file of the server's, it takes that one's place.
    core.rename("\\b.txt", "\\there.txt").unwrap();
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["there.txt".into()], 0));
    assert_eq!(mock.bytes(&mock.find(None, "there.txt").unwrap()), b"mine");
    // Emptied, it is an empty file; deleted, it is gone.
    refused(&core, &mock, "\\c.txt", b"mine");
    let h = core.open("\\c.txt").unwrap();
    core.overwrite(&h).unwrap();
    core.cleanup(&h);
    core.close(&h);
    assert_eq!((core.resolve("\\c.txt").unwrap().unwrap().size, kept(&dir)), (0, 0));
    refused(&core, &mock, "\\d.txt", b"mine");
    delete(&core, "\\d.txt");
    assert!(core.resolve("\\d.txt").unwrap().is_none());
    assert_eq!(kept(&dir), 0);
}

/// As many programs save, after an earlier save of the file was refused.
#[test]
fn a_kept_file_ends_when_a_temporary_one_replaces_it() {
    for data in [&b"two"[..], b""] {
        let (mock, core, dir) = setup();
        refused(&core, &mock, "\\a.txt", b"one");
        save(&core, "\\a.tmp", data);
        core.rename("\\a.tmp", "\\a.txt").unwrap();
        assert_eq!((core.resolve("\\a.txt").unwrap().unwrap().size, kept(&dir)), (data.len() as u64, 0));
        super::stay_empty::later(&core, Duration::from_secs(20));
        core.retry_unsaved();
        assert_eq!(names(&mock), ["a.txt"]);
        assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), data);
    }
}

/// `touch a; mv a b` leaves b empty.
#[test]
fn an_empty_file_renamed_over_another_replaces_it() {
    let (mock, core, _d) = setup();
    save(&core, "\\b.txt", b"old");
    core.cleanup(&core.create("\\a.txt", false).unwrap());
    core.rename("\\a.txt", "\\b.txt").unwrap();
    assert_eq!(names(&mock), ["b.txt"]);
    assert_eq!(mock.bytes(&mock.find(None, "b.txt").unwrap()), b"");
    assert!(core.resolve("\\a.txt").unwrap().is_none());
}
