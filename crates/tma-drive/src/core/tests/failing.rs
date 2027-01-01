//! The server refuses, or does not answer: apps hear of it, and nothing is lost.

use super::elsewhere::put;
use super::*;

/// Only a file that the server says is gone is not found: any other failure may pass, and
/// calling that "no such file" has programs take the document for deleted.
#[test]
fn a_failed_download_is_an_error_of_its_own() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"there");
    let handle = core.open("\\a.txt").unwrap();
    mock.download_fails.store(true, Ordering::Relaxed);
    let failed = Err(FsError::Io("no answer".into()));
    assert_eq!(core.read(&handle, 0, &mut [0; 8]), failed);
    assert_eq!(core.write(&handle, 0, b"x", false, false), failed);
    mock.download_fails.store(false, Ordering::Relaxed);
    mock.items.lock().unwrap().clear();
    assert_eq!(core.read(&handle, 0, &mut [0; 8]), Err(FsError::NotFound));
    assert_eq!(core.write(&handle, 0, b"x", false, false), Err(FsError::NotFound));
}

/// The replace got no answer, so the file is still there: no "a (1).txt" beside it.
#[test]
fn a_replace_that_fails_is_not_uploaded_as_a_new_file() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    *mock.replace_fails.lock().unwrap() = Some("403".into());
    let h = core.create("\\a.txt", false).unwrap();
    core.write(&h, 0, b"v2", false, false).unwrap();
    assert!(core.flush(&h).is_err());
    core.cleanup(&h);
    core.close(&h);
    assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".into()], 1));
    *mock.replace_fails.lock().unwrap() = None;
    core.retry_unsaved();
    assert_eq!((names(&mock), mock.bytes(&id)), (vec!["a.txt".into()], b"v2".to_vec()));
    // An editor's save by rename says so too, and works once the server does.
    *mock.replace_fails.lock().unwrap() = Some("403".into());
    save(&core, "\\~WRD0001.tmp", b"v3");
    assert!(core.rename("\\~WRD0001.tmp", "\\a.txt").is_err());
    *mock.replace_fails.lock().unwrap() = None;
    core.rename("\\~WRD0001.tmp", "\\a.txt").unwrap();
    assert_eq!((names(&mock), mock.bytes(&id)), (vec!["a.txt".into()], b"v3".to_vec()));
}

/// Gone between the lookup and the save, the file is made again.
#[test]
fn a_file_deleted_under_a_save_is_uploaded() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    *mock.replace_fails.lock().unwrap() = Some(GONE.into());
    mock.items.lock().unwrap().clear();
    mock.items.lock().unwrap().insert("ghost".into(), (None, "a.txt".into(), false, b"v1".to_vec()));
    core.close(&core.open("\\a.txt").unwrap());
    save(&core, "\\~WRD0001.tmp", b"v2");
    core.rename("\\~WRD0001.tmp", "\\a.txt").unwrap();
    assert_eq!(*mock.uploads.lock().unwrap(), 2);
}

#[test]
fn a_failed_delete_is_reported() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    save(&core, "\\b.docx", b"v1");
    core.rename("\\b.docx", "\\b.tmp").unwrap();
    mock.fail(true);
    for path in ["\\a.txt", "\\b.tmp"] {
        assert!(matches!(core.delete(&core.open(path).unwrap()), Err(FsError::Io(_))), "{path}");
    }
    mock.fail(false);
    assert!(core.resolve("\\b.tmp").unwrap().is_some(), "still there");
    assert_eq!(names(&mock), ["a.txt", "b.docx"]);
    // Deleted elsewhere already: there is nothing left to do.
    let a = core.open("\\a.txt").unwrap();
    let id = mock.find(None, "a.txt").unwrap();
    mock.items.lock().unwrap().remove(&id);
    core.delete(&a).unwrap();
}

/// A folder that could not be listed may hold anything.
#[test]
fn a_folder_that_cannot_be_listed_is_not_deleted() {
    let (mock, core, _d) = setup();
    core.create("\\Dir", true).unwrap();
    let folder = core.open("\\Dir").unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    assert!(matches!(core.can_delete(&folder), Err(FsError::Io(_))));
}

/// The server is gone right after it moved the replaced file to the trash, and back later.
#[test]
fn what_a_failed_rename_replaced_comes_back_later() {
    for renamed_again in [false, true] {
        let (mock, core, dir) = setup();
        save(&core, "\\new.txt", b"new");
        save(&core, "\\old.txt", b"old");
        let server = mock.clone();
        *mock.deleted.lock().unwrap() = Some(Box::new(move || server.fail(true)));
        assert!(core.rename("\\new.txt", "\\old.txt").is_err());
        assert_eq!(names(&mock), ["new.txt"]);
        mock.fail(false);
        if renamed_again {
            core.rename("\\new.txt", "\\old.txt").unwrap();
        }
        // Also after a restart.
        let again = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
        again.recover_unsaved();
        again.retry_put_back();
        assert_eq!(names(&mock), if renamed_again { vec!["old.txt"] } else { vec!["new.txt", "old.txt"] });
        assert_eq!(std::fs::read_dir(dir.0.join("unsaved")).unwrap().count(), 0);
    }
}

/// An app writes the document anew after renaming the old one away, and then drops that.
#[test]
fn deleting_the_backup_leaves_a_document_that_was_written_anew() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.docx", b"v1");
    core.rename("\\a.docx", "\\a.tmp").unwrap();
    save(&core, "\\a.docx", b"v2");
    delete(&core, "\\a.tmp");
    assert_eq!(names(&mock), ["a.docx"]);
    assert_eq!(mock.bytes(&mock.find(None, "a.docx").unwrap()), b"v2");
}

/// Writing one byte does not open the rest of a file to a program that may only save.
#[test]
fn save_only_holds_after_a_write() {
    let (_mock, core, _d) = setup();
    save(&core, "\\s.txt", b"secret");
    core.deny_read.store(true, Ordering::Relaxed);
    let h = core.open("\\s.txt").unwrap();
    core.write(&h, 0, b"S", false, false).unwrap();
    let mut buf = [0u8; 8];
    assert_eq!(core.read(&h, 0, &mut buf), Err(FsError::AccessDenied));
    // What a program wrote itself it may read back.
    core.overwrite(&h).unwrap();
    core.write(&h, 0, b"mine", false, false).unwrap();
    assert_eq!(core.read(&h, 0, &mut buf), Ok(4));
}

/// The drive closes while programs have files open: what they wrote is not lost, and they
/// hear that nothing more is taken.
#[test]
fn files_still_open_when_the_drive_closes_are_kept() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    core.invalidate_all();
    let (old, new, read) =
        (core.open("\\a.txt").unwrap(), core.create("\\b.txt", false).unwrap(), core.open("\\a.txt"));
    core.overwrite(&old).unwrap();
    for h in [&old, &new] {
        core.write(h, 0, b"mine", false, false).unwrap();
    }
    for h in [&old, &new, &read.unwrap()] {
        core.keep(h);
        assert!(core.write(h, 4, b"more", false, false).is_err());
    }
    assert_eq!((kept(&dir), mock.bytes(&id)), (2, b"v1".to_vec()));
    core.retry_unsaved();
    assert_eq!((names(&mock), mock.bytes(&id)), (vec!["a.txt".into(), "b.txt".into()], b"mine".to_vec()));
}

/// Renamed while a transfer holds the file, it answers to its new name at once.
#[test]
fn an_open_file_follows_a_rename() {
    let (mock, core, _d) = setup();
    core.create("\\Dir", true).unwrap();
    let h = core.create("\\Dir\\a.txt", false).unwrap();
    core.write(&h, 0, b"one", false, false).unwrap();
    {
        let _busy = h.hold();
        h.renamed("\\Dir\\a.txt", "\\Dir\\b.txt");
        assert_eq!(h.node().path, "\\Dir\\b.txt");
        assert_eq!(h.size(), 3);
    }
    assert_eq!(h.node().path, "\\Dir\\b.txt");
    core.cleanup(&h);
    core.close(&h);
    assert!(mock.find(mock.find(None, "Dir").as_deref(), "b.txt").is_some());
}

/// Someone replaced a file by another one of its name while an edit of it was kept here. Only
/// that other one is deleted, or not even that.
#[test]
fn a_kept_edit_outlives_the_file_that_took_its_place() {
    for fails in [true, false] {
        let (mock, core, dir) = setup();
        save(&core, "\\a.txt", b"one");
        mock.fail(true);
        save_again(&core, "\\a.txt", b"edited", true);
        mock.fail(false);
        assert_eq!(kept(&dir), 1);
        mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
        put(&mock, "theirs", None, "a.txt", false, b"theirs");
        core.invalidate_all();
        mock.fail(fails);
        assert_eq!(core.remove("\\a.txt", &[]).is_err(), fails);
        mock.fail(false);
        (0..3).for_each(|_| core.retry_unsaved());
        assert_eq!(kept(&dir), 0, "fails: {fails}");
        let texts: Vec<_> = names(&mock).iter().map(|name| mock.bytes(&mock.find(None, name).unwrap())).collect();
        assert!(texts.contains(&b"edited".to_vec()), "fails: {fails}, there is {:?}", names(&mock));
        assert_eq!((texts.len(), mock.bytes("theirs").is_empty()), (1 + usize::from(fails), !fails));
    }
}

/// A new file is only here, and someone else has made one of its name. Whoever deletes or
/// replaces what is listed there means theirs.
#[test]
fn a_new_file_outlives_the_one_that_hides_it() {
    for (deletes, fails) in [(true, false), (true, true), (false, false)] {
        let (mock, core, dir) = setup();
        save(&core, "\\x.txt", b"x");
        mock.fail(true);
        save(&core, "\\n.txt", b"mine");
        mock.fail(false);
        put(&mock, "theirs", None, "n.txt", false, b"theirs");
        core.invalidate_all();
        mock.fail(fails);
        if deletes {
            assert_eq!(core.remove("\\n.txt", &[]).is_err(), fails);
        } else {
            assert_eq!(read(&core, "\\n.txt"), b"theirs");
            core.rename("\\x.txt", "\\n.txt").unwrap();
        }
        mock.fail(false);
        (0..3).for_each(|_| core.retry_unsaved());
        assert_eq!(kept(&dir), 0);
        let texts: Vec<_> = names(&mock).iter().map(|name| mock.bytes(&mock.find(None, name).unwrap())).collect();
        assert!(texts.contains(&b"mine".to_vec()), "deletes: {deletes}, fails: {fails}, {:?}", names(&mock));
        if !deletes {
            assert_eq!(mock.bytes(&mock.find(None, "n.txt").unwrap()), b"x");
        }
    }
}

/// It had arrived, and only the answer was lost: that is the file, and it is deleted.
#[test]
fn a_new_file_that_had_arrived_is_deleted_with_what_is_kept_of_it() {
    let (mock, core, dir) = setup();
    *mock.lost.lock().unwrap() = true;
    save(&core, "\\n.txt", b"mine");
    assert_eq!((names(&mock), kept(&dir)), (vec!["n.txt".to_string()], 1));
    core.invalidate_all();
    assert_eq!(core.remove("\\n.txt", &[]), Ok(()));
    (0..3).for_each(|_| core.retry_unsaved());
    assert_eq!((names(&mock), kept(&dir)), (vec![], 0));
}

/// Replaced here, a file goes with what was still to be sent of it.
#[test]
fn a_kept_edit_goes_with_the_file_that_is_replaced() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"one");
    save(&core, "\\x.txt", b"x");
    mock.fail(true);
    save_again(&core, "\\a.txt", b"edited", true);
    mock.fail(false);
    core.rename("\\x.txt", "\\a.txt").unwrap();
    (0..3).for_each(|_| core.retry_unsaved());
    assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".to_string()], 0));
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"x");
}

/// The program is told that the rename failed, and the file it was to replace stays with its edit.
#[test]
fn a_refused_rename_to_a_scratch_name_keeps_the_edit_there() {
    let (mock, core, dir) = setup();
    save(&core, "\\x.txt", b"x");
    put(&mock, "one", None, "20261230", false, b"one");
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\20261230", b"edited", true);
    assert_eq!(kept(&dir), 1);
    assert!(core.rename("\\x.txt", "\\20261230").is_err());
    mock.fail(false);
    (0..3).for_each(|_| core.retry_unsaved());
    assert_eq!((names(&mock).len(), kept(&dir)), (2, 0));
    assert_eq!(mock.bytes(&mock.find(None, "20261230").unwrap()), b"edited");
}

/// Written anew after it was renamed to a backup name, while the folder could not be listed.
#[test]
fn a_document_written_anew_during_an_outage_is_no_conflict() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    let new = core.create("\\a.txt", false).unwrap();
    core.write(&new, 0, b"new", false, false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    core.cleanup(&new);
    core.close(&new);
    assert_eq!(kept(&dir), 1);
    mock.list_fails.store(false, Ordering::Relaxed);
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".to_string()], 0));
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"new");
}

/// The rename fails, and the scratch file that was to go is nowhere else.
#[test]
fn a_failed_rename_leaves_the_scratch_file_there() {
    let (mock, core, _d) = setup();
    for (from, to) in [("\\a.tmp", "\\b.tmp"), ("\\a.txt", "\\a.txt.tmp")] {
        save(&core, from, b"from");
        save(&core, to, b"to");
        core.invalidate_all();
        mock.list_fails.store(true, Ordering::Relaxed);
        let renamed = core.rename(from, to);
        mock.list_fails.store(false, Ordering::Relaxed);
        let left = if renamed.is_ok() { b"from".to_vec() } else { b"to".to_vec() };
        assert_eq!(read(&core, to), left, "{from}: {renamed:?}");
    }
}

/// Whether the open file is the one that goes is not known then.
#[test]
fn nothing_is_deleted_while_the_folder_cannot_be_listed() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let open = Arc::new(core.open("\\a.txt").unwrap());
    core.write(&open, 0, b"new", false, false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    assert!(core.orphan(std::slice::from_ref(&open), || Ok(true)).is_err());
    mock.list_fails.store(false, Ordering::Relaxed);
    core.cleanup(&open);
    core.close(&open);
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"new");
}
