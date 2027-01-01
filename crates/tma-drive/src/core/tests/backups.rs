//! Files renamed to a scratch name, whose document is then written anew.

use super::*;

/// However the document gets its new contents, the old ones stay at the backup's name.
#[test]
fn a_backup_keeps_the_old_contents() {
    for how in ["written", "temporary copy", "renamed"] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"old");
        core.rename("\\a.txt", "\\a.tmp").unwrap();
        match how {
            "written" => save(&core, "\\a.txt", b"new"),
            "renamed" => {
                save(&core, "\\b.txt", b"new");
                core.rename("\\b.txt", "\\a.txt").unwrap();
            }
            _ => {
                save(&core, "\\b.tmp", b"new");
                core.rename("\\b.tmp", "\\a.txt").unwrap();
            }
        }
        assert_eq!((read(&core, "\\a.tmp"), read(&core, "\\a.txt")), (b"old".to_vec(), b"new".to_vec()), "{how}");
        assert_eq!(names(&mock), ["a.txt"], "{how}");
        // Put back, it is the document again.
        core.rename("\\a.tmp", "\\a.txt").unwrap();
        assert_eq!((read(&core, "\\a.txt"), names(&mock)), (b"old".to_vec(), vec!["a.txt".to_string()]), "{how}");
    }
}

/// Office deletes its backup right after the save: it is not worth a download.
#[test]
fn an_office_backup_is_not_downloaded() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.docx", b"v1");
    let (downloaded, seen) = std::sync::mpsc::channel();
    *mock.downloading.lock().unwrap() = Some(Box::new(move || downloaded.send(()).unwrap()));
    office_save(&core, "\\a.docx", "\\~WRL0001.tmp", "\\~WRD0000.tmp", b"v2");
    // Kept by a program that crashed, it never shows the new contents as the old ones.
    core.rename("\\a.docx", "\\~WRL0002.tmp").unwrap();
    save(&core, "\\a.docx", b"v3");
    let backup = core.open("\\~WRL0002.tmp").unwrap();
    assert!(core.read(&backup, 0, &mut [0; 8]).is_err());
    assert!(core.rename("\\~WRL0002.tmp", "\\a.docx").is_err());
    delete(&core, "\\~WRL0002.tmp");
    assert_eq!(names(&mock), ["a.docx"]);
    assert!(seen.try_recv().is_err(), "downloaded");
}

/// Any other file may be meant to stay under such a name.
#[test]
fn a_name_like_an_office_backup_keeps_the_old_contents() {
    let (_mock, core, _d) = setup();
    save(&core, "\\data.bin", b"old");
    core.rename("\\data.bin", "\\A1B2C3D4").unwrap();
    save(&core, "\\data.bin", b"new");
    assert_eq!((read(&core, "\\A1B2C3D4"), read(&core, "\\data.bin")), (b"old".to_vec(), b"new".to_vec()));
}

/// The old contents cannot be fetched, so they are not written over either.
#[test]
fn a_backup_that_cannot_be_fetched_stops_the_save() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"old");
    let id = mock.find(None, "a.txt").unwrap();
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    mock.download_fails.store(true, Ordering::Relaxed);
    save(&core, "\\a.txt", b"new");
    assert_eq!((mock.bytes(&id), kept(&dir)), (b"old".to_vec(), 1));
    mock.download_fails.store(false, Ordering::Relaxed);
    core.retry_unsaved();
    assert_eq!((read(&core, "\\a.tmp"), mock.bytes(&id)), (b"old".to_vec(), b"new".to_vec()));
}

/// Nobody had opened the file before it was renamed away: the drive knows what it was at.
#[test]
fn a_document_nobody_opened_is_written_anew_as_itself() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"old");
    let restarted = Core::new(mock.clone(), dir.0.clone(), true).unwrap();
    restarted.rename("\\a.txt", "\\a.tmp").unwrap();
    save(&restarted, "\\a.txt", b"new");
    assert_eq!((names(&mock), read(&restarted, "\\a.txt")), (vec!["a.txt".to_string()], b"new".to_vec()));
}

/// A backup renamed over another one replaces it.
#[test]
fn a_backup_takes_the_place_of_another() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"a");
    save(&core, "\\b.txt", b"b");
    core.rename("\\a.txt", "\\x.tmp").unwrap();
    core.rename("\\b.txt", "\\x.tmp").unwrap();
    assert_eq!((read(&core, "\\x.tmp"), names(&mock)), (b"b".to_vec(), vec!["b.txt".to_string()]));
    core.rename("\\x.tmp", "\\b.txt").unwrap();
    assert_eq!((read(&core, "\\b.txt"), names(&mock)), (b"b".to_vec(), vec!["b.txt".to_string()]));
}

/// Renamed away and deleted there, a file with a kept save is deleted for good.
#[test]
fn a_kept_save_does_not_outlive_a_deleted_backup() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    core.invalidate_all();
    mock.fail(true);
    save_again(&core, "\\a.txt", b"mine", false);
    mock.fail(false);
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    delete(&core, "\\a.tmp");
    core.retry_unsaved();
    assert_eq!((names(&mock).len(), kept(&dir)), (0, 0));
}

/// The drive closes before the document that is written anew was sent.
#[test]
fn a_kept_save_replaces_what_was_renamed_away() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    let h = core.create("\\a.txt", false).unwrap();
    core.write(&h, 0, b"new", false, false).unwrap();
    core.keep_all(vec![Arc::new(h)]);
    assert_eq!((names(&mock), read(&core, "\\a.txt")), (vec!["a.txt".to_string()], b"new".to_vec()));
}

/// Renamed while it is open, it is one file with what is written to it from then on.
#[test]
fn an_open_file_becomes_the_backup() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    let open = core.open("\\a.txt").unwrap();
    core.write(&open, 0, b"more", false, false).unwrap();
    core.rename_open("\\a.txt", "\\a.tmp", 0, true, Some(&open), &|at| open.renamed("\\a.txt", at)).unwrap();
    core.write(&open, 4, b"!", false, false).unwrap();
    core.cleanup(&open);
    core.close(&open);
    assert_eq!(read(&core, "\\a.tmp"), b"more!");
    // The server got what was written before that, and no more.
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"more");
}

/// The new file is empty, or gone again. The old one does not come back under its name.
#[test]
fn a_file_renamed_away_leaves_its_name() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    save(&core, "\\a.txt", b"");
    core.rename("\\a.txt", "\\b.txt").unwrap();
    assert!(core.resolve("\\a.txt").unwrap().is_none());
    assert_eq!((read(&core, "\\a.tmp"), read(&core, "\\b.txt")), (b"old".to_vec(), Vec::new()));

    save(&core, "\\c.txt", b"old");
    core.rename("\\c.txt", "\\c.tmp").unwrap();
    make(&core, "\\c.txt");
    delete(&core, "\\c.txt");
    assert!(core.resolve("\\c.txt").unwrap().is_none());
    core.rename("\\c.tmp", "\\c.txt").unwrap();
    assert_eq!(read(&core, "\\c.txt"), b"old");
    assert_eq!(names(&mock).iter().filter(|n| *n == "c.txt").count(), 1);
}

/// A new file that nothing is written to.
fn make(core: &Core, path: &str) {
    let new = core.create(path, false).unwrap();
    core.cleanup(&new);
    core.close(&new);
}

/// The new file is empty, so it is only here when the backup is renamed.
#[test]
fn a_new_file_stays_when_the_backup_goes() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    make(&core, "\\a.txt");
    core.rename("\\a.tmp", "\\b.txt").unwrap();
    assert_eq!(names(&mock), ["a.txt", "b.txt"]);
    assert_eq!((read(&core, "\\a.txt"), read(&core, "\\b.txt")), (Vec::new(), b"old".to_vec()));
}

/// `mv log log.tmp; touch log; mv log.tmp log.1`: the new one is closed during the last rename.
#[test]
fn a_new_file_closed_as_the_backup_is_renamed_stays() {
    let (mock, core, _d) = setup();
    let core = Arc::new(core);
    save(&core, "\\log", b"old");
    core.rename("\\log", "\\log.tmp").unwrap();
    let (new, closing) = (core.create("\\log", false).unwrap(), core.clone());
    *mock.renamed.lock().unwrap() = Some(Box::new(move || {
        closing.cleanup(&new);
        closing.close(&new);
    }));
    core.rename("\\log.tmp", "\\log.1").unwrap();
    assert!(mock.renamed.lock().unwrap().is_none(), "closed too late");
    assert_eq!((read(&core, "\\log"), read(&core, "\\log.1")), (Vec::new(), b"old".to_vec()));
    save(&core, "\\log", b"new");
    assert_eq!((names(&mock), read(&core, "\\log.1")), (vec!["log".into(), "log.1".into()], b"old".to_vec()));
}

/// The backup is renamed just while the new file is being sent over the old one.
#[test]
fn a_backup_renamed_during_the_save_has_the_old_contents() {
    let (mock, core, _d) = setup();
    let core = Arc::new(core);
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    let (other, (renamer, renaming)) = (core.clone(), std::sync::mpsc::channel());
    *mock.downloading.lock().unwrap() = Some(Box::new(move || {
        renamer.send(std::thread::spawn(move || other.rename("\\a.tmp", "\\b.txt"))).unwrap();
        std::thread::sleep(Duration::from_millis(200));
    }));
    save(&core, "\\a.txt", b"new");
    renaming.recv().unwrap().join().unwrap().unwrap();
    assert_eq!((read(&core, "\\a.txt"), read(&core, "\\b.txt")), (b"new".to_vec(), b"old".to_vec()));
}

/// The new file was deleted and made again, and it is still the next version of the old one.
#[test]
fn a_deleted_new_file_does_not_make_the_next_one_a_conflict() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    make(&core, "\\a.txt");
    delete(&core, "\\a.txt");
    save(&core, "\\a.txt", b"new");
    assert_eq!(names(&mock), ["a.txt"]);
    assert_eq!((read(&core, "\\a.txt"), read(&core, "\\a.tmp")), (b"new".to_vec(), b"old".to_vec()));
}

/// The backup takes the name back, and nothing of the empty new file is left under it.
#[test]
fn a_backup_replaces_a_new_file() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\a.tmp").unwrap();
    make(&core, "\\a.txt");
    core.rename("\\a.tmp", "\\a.txt").unwrap();
    assert_eq!((read(&core, "\\a.txt"), names(&mock)), (b"old".to_vec(), vec!["a.txt".to_string()]));
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    core.invalidate_all();
    assert!(core.resolve("\\a.txt").unwrap().is_none());
}

/// The web app takes any name, so the server may have a file under one that is only local here.
#[test]
fn a_backup_replaces_a_file_on_the_server() {
    let (mock, core, dir) = setup();
    let theirs = dir.0.join("theirs");
    std::fs::write(&theirs, b"theirs").unwrap();
    mock.upload(None, "x.tmp", &theirs).unwrap();
    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\x.tmp").unwrap();
    assert_eq!((names(&mock), read(&core, "\\x.tmp")), (vec!["a.txt".to_string()], b"old".to_vec()));
    core.rename("\\x.tmp", "\\a.txt").unwrap();
    assert!(core.resolve("\\x.tmp").unwrap().is_none());
}

/// The edit was refused before the document was renamed away, and it is still to be sent. Also
/// when the folder is renamed before the backup is put back.
#[test]
fn a_kept_edit_outlives_a_backup_put_back() {
    for (looked_at, folder) in [(false, "Dir"), (true, "Dir"), (false, "New"), (true, "New")] {
        let (mock, core, _d) = setup();
        core.create("\\Dir", true).unwrap();
        save(&core, "\\Dir\\a.txt", b"old");
        mock.fail(true);
        save_again(&core, "\\Dir\\a.txt", b"mine", true);
        mock.fail(false);
        core.rename("\\Dir\\a.txt", "\\Dir\\a.tmp").unwrap();
        if looked_at {
            read(&core, "\\Dir\\a.tmp");
        }
        core.rename("\\Dir", &format!("\\{folder}")).unwrap();
        core.rename(&format!("\\{folder}\\a.tmp"), &format!("\\{folder}\\a.txt")).unwrap();
        core.retry_unsaved();
        let there = mock.list(mock.find(None, folder).as_deref()).unwrap();
        assert!(there.iter().any(|e| mock.bytes(&e.id) == b"mine"), "{folder}, looked at: {looked_at}");
    }
}

#[test]
fn a_backup_and_its_document_follow_their_folder() {
    let (mock, core, _d) = setup();
    core.create("\\Dir", true).unwrap();
    save(&core, "\\Dir\\a.txt", b"old");
    let id = mock.find(mock.find(None, "Dir").as_deref(), "a.txt");
    core.rename("\\Dir\\a.txt", "\\Dir\\a.tmp").unwrap();
    core.rename("\\Dir", "\\New").unwrap();
    let listed = |core: &Core| {
        let there = core.children(&core.resolve("\\New").unwrap().unwrap()).unwrap();
        there.into_iter().map(|node| node.name).collect::<Vec<_>>()
    };
    assert_eq!(listed(&core), ["a.tmp"]);
    save(&core, "\\New\\a.txt", b"new");
    assert_eq!((read(&core, "\\New\\a.tmp"), read(&core, "\\New\\a.txt")), (b"old".to_vec(), b"new".to_vec()));
    assert_eq!(mock.find(mock.find(None, "New").as_deref(), "a.txt"), id);
    core.rename("\\New\\a.tmp", "\\New\\a.txt").unwrap();
    assert_eq!((listed(&core), read(&core, "\\New\\a.txt")), (vec!["a.txt".to_string()], b"old".to_vec()));
}

/// The backup is what the file held here, though the server did not take that yet.
#[test]
fn a_backup_holds_a_save_that_waits() {
    let (mock, core, _d) = setup();
    save(&core, "\\b.txt", b"one");
    mock.fail(true);
    save_again(&core, "\\b.txt", b"two", true);
    mock.fail(false);
    core.rename("\\b.txt", "\\b.tmp").unwrap();
    make(&core, "\\b.txt");
    assert_eq!(read(&core, "\\b.tmp"), b"two");
    core.rename("\\b.tmp", "\\a.txt").unwrap();
    lock(&core.unsaved.refused).clear();
    core.retry_unsaved();
    assert_eq!(read(&core, "\\a.txt"), b"two");
}

/// A backup that was read holds its contents itself: the document written anew since is not its own.
#[test]
fn deleting_an_old_backup_leaves_the_document() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"one");
    core.rename("\\a.txt", "\\1.tmp").unwrap();
    assert_eq!(read(&core, "\\1.tmp"), b"one");
    save(&core, "\\a.txt", b"two");
    core.rename("\\a.txt", "\\2.tmp").unwrap();
    delete(&core, "\\1.tmp");
    assert_eq!((names(&mock), read(&core, "\\2.tmp")), (vec!["a.txt".to_string()], b"two".to_vec()));
    core.rename("\\2.tmp", "\\a.txt").unwrap();
    assert_eq!(read(&core, "\\a.txt"), b"two");
}

/// Someone deleted a folder and made another one of its name.
#[test]
fn a_new_folder_does_not_show_what_the_old_one_held() {
    let (mock, core, _d) = setup();
    let made = core.create("\\P", true).unwrap();
    core.close(&made);
    save(&core, "\\P\\old.txt", b"old");
    let before = core.resolve("\\P").unwrap().unwrap();
    assert_eq!(core.children(&before).unwrap().len(), 1);
    mock.delete(before.id.as_deref().unwrap()).unwrap();
    mock.mkdir(None, "P").unwrap();
    core.invalidate("\\");
    let now = core.resolve("\\P").unwrap().unwrap();
    assert_ne!(now.id, before.id);
    assert!(core.children(&now).unwrap().is_empty());
}
