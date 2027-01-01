//! Whose version a save replaces: only one that the program has seen.

use super::*;

const EDITOR: u32 = 7;
const OTHER: u32 = 8;

fn read_as(core: &Core, path: &str, by: u32) -> Vec<u8> {
    let handle = core.open_by(path, by).unwrap();
    let mut buf = vec![0; 64];
    let read = core.read_by(&handle, by, 0, &mut buf).unwrap_or(0);
    buf.truncate(read);
    core.close(&handle);
    buf
}

/// Open and replace, as `echo > file` and most editors do.
fn write_as(core: &Core, path: &str, by: u32, data: &[u8]) {
    let handle = core.open_by(path, by).unwrap();
    core.overwrite_by(&handle, by).unwrap();
    core.write_by(&handle, by, Some(0), data, false).unwrap();
    core.cleanup(&handle);
    core.close(&handle);
}

/// The drive has listed what someone else saved.
fn someone_else_saved(mock: &Mock, core: &Core, id: &str, data: &[u8]) {
    someone_else_saves(mock, id, data);
    core.invalidate_all();
}

/// It goes on reading the open file that it has replaced, as programs do that load a big
/// document bit by bit.
#[test]
fn what_is_read_of_a_replaced_file_changes_nothing() {
    for in_place in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let id = mock.find(None, "a.txt").unwrap();
        let old = [Arc::new(core.open_by("\\a.txt", EDITOR).unwrap())];
        save(&core, "\\new.txt", b"v2");
        core.orphan(&old, || core.rename_by("\\new.txt", "\\a.txt", EDITOR, true).map(|()| true)).unwrap();
        assert_eq!(core.read_by(&old[0], EDITOR, 0, &mut [0; 8]), Ok(2));
        if in_place {
            write_as(&core, "\\a.txt", EDITOR, b"v3");
        } else {
            save(&core, "\\new.txt", b"v3");
            core.rename_by("\\new.txt", "\\a.txt", EDITOR, true).unwrap();
        }
        assert_eq!(names(&mock), ["a.txt"], "in place: {in_place}, it was {id}");
        assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"v3");
    }
}

#[test]
fn a_program_does_not_replace_what_it_has_not_seen() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    assert_eq!(read_as(&core, "\\a.txt", EDITOR), b"v1");
    someone_else_saved(&mock, &core, &id, b"theirs");
    write_as(&core, "\\a.txt", EDITOR, b"mine");
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
    // Its next saves go on in the copy it has.
    write_as(&core, "\\a.txt", EDITOR, b"mine too");
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine too".to_vec())));
    assert_eq!(names(&mock).len(), 2);
    // Having read theirs, it means to replace that.
    assert_eq!(read_as(&core, "\\a.txt", EDITOR), b"theirs");
    write_as(&core, "\\a.txt", EDITOR, b"both");
    assert_eq!((mock.bytes(&id), names(&mock).len()), (b"both".to_vec(), 2));
}

/// Part of the file is written over, or it is cut off, without being emptied first.
#[test]
fn a_change_in_place_does_not_replace_what_was_not_seen() {
    for cut in [false, true] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"first");
        let id = mock.find(None, "a.txt").unwrap();
        read_as(&core, "\\a.txt", EDITOR);
        someone_else_saved(&mock, &core, &id, b"theirs");
        // The second change is made to the copy that has the first.
        for (offset, copy) in [(0, if cut { "th" } else { "XYeirs" }), (1, if cut { "t" } else { "XXYirs" })] {
            let handle = core.open_by("\\a.txt", EDITOR).unwrap();
            if cut {
                core.set_size_by(&handle, EDITOR, 2 - offset).unwrap();
            } else {
                core.write_by(&handle, EDITOR, Some(offset), b"XY", false).unwrap();
            }
            core.cleanup(&handle);
            core.close(&handle);
            assert_eq!((mock.bytes(&id), names(&mock).len()), (b"theirs".to_vec(), 2));
            assert_eq!(String::from_utf8(conflicted_copy(&mock).unwrap()).unwrap(), copy);
        }
    }
}

/// `cp` and `echo >` never look at what they replace, so there is no conflict.
#[test]
fn a_program_that_never_read_it_replaces_the_file() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    read_as(&core, "\\a.txt", EDITOR);
    someone_else_saved(&mock, &core, &id, b"theirs");
    write_as(&core, "\\a.txt", OTHER, b"copied");
    assert_eq!((mock.bytes(&id), names(&mock).len()), (b"copied".to_vec(), 1));
}

/// Two programs here save the same file in turn, as on any disk.
#[test]
fn what_another_program_here_saved_is_no_conflict() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    read_as(&core, "\\a.txt", EDITOR);
    write_as(&core, "\\a.txt", OTHER, b"v2");
    core.invalidate_all();
    write_as(&core, "\\a.txt", EDITOR, b"v3");
    assert_eq!((names(&mock), read_as(&core, "\\a.txt", OTHER)), (vec!["a.txt".to_string()], b"v3".to_vec()));
}

/// What is only added at the end replaces nothing.
#[test]
fn adding_to_a_newer_version_is_no_conflict() {
    let (mock, core, _d) = setup();
    save(&core, "\\log.txt", b"one ");
    let id = mock.find(None, "log.txt").unwrap();
    read_as(&core, "\\log.txt", EDITOR);
    someone_else_saved(&mock, &core, &id, b"one two ");
    let handle = core.open_by("\\log.txt", EDITOR).unwrap();
    core.write_by(&handle, EDITOR, None, b"three", false).unwrap();
    core.cleanup(&handle);
    assert_eq!((mock.bytes(&id), names(&mock).len()), (b"one two three".to_vec(), 1));
}

/// Saved to a new file that is renamed over the old one, whatever its name.
#[test]
fn a_rename_does_not_replace_what_was_not_seen() {
    for temp in ["\\.goutputstream-AB12", "\\new.tmp"] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let id = mock.find(None, "a.txt").unwrap();
        read_as(&core, "\\a.txt", EDITOR);
        someone_else_saved(&mock, &core, &id, b"theirs");
        for text in [&b"mine"[..], b"mine too"] {
            save(&core, temp, text);
            let at = core.rename_open(temp, "\\a.txt", EDITOR, true, None, &|_| ()).unwrap();
            assert!(at.contains("(conflicted copy "), "{at}");
            assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(text.to_vec())), "{temp}");
        }
        assert_eq!(names(&mock).len(), 2, "{temp}");
        // Seen, it is replaced.
        read_as(&core, "\\a.txt", EDITOR);
        save(&core, temp, b"both");
        core.rename_by(temp, "\\a.txt", EDITOR, true).unwrap();
        assert_eq!(read_as(&core, "\\a.txt", OTHER), b"both", "{temp}");
    }
}

/// vim renames the file to a backup, writes it anew and deletes the backup: with that would go
/// what someone else had just saved.
#[test]
fn a_deleted_backup_does_not_take_their_version_along() {
    let (mock, core, _d) = setup();
    for theirs in [false, true] {
        save(&core, "\\a.txt", b"v1");
        read_as(&core, "\\a.txt", EDITOR);
        if theirs {
            someone_else_saves(&mock, &mock.find(None, "a.txt").unwrap(), b"theirs");
        }
        core.rename_by("\\a.txt", "\\a.txt~", EDITOR, true).unwrap();
        let handle = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
        core.write(&handle, 0, b"mine", false, false).unwrap();
        core.cleanup(&handle);
        // Refused the first time.
        mock.fail(true);
        assert!(core.remove("\\a.txt~", &[]).is_err());
        mock.fail(false);
        core.remove("\\a.txt~", &[]).unwrap();
        assert_eq!(read_as(&core, "\\a.txt", EDITOR), b"mine");
        assert_eq!(conflicted_copy(&mock), theirs.then(|| b"theirs".to_vec()));
        assert_eq!(names(&mock).len(), if theirs { 2 } else { 1 });
    }
}

/// The open file is the copy from then on, and its old path is their file again.
#[test]
fn an_open_file_goes_on_as_the_conflicted_copy() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    let handle = core.open("\\a.txt").unwrap();
    core.write(&handle, 0, b"m1", false, false).unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.save(&handle).unwrap();
    let copy = handle.went_aside().unwrap();
    assert!(copy.contains("(conflicted copy ") && handle.went_aside().is_none(), "{copy}");
    core.write(&handle, 0, b"m2", false, false).unwrap();
    core.save(&handle).unwrap();
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"m2".to_vec())));
    assert_eq!(
        (names(&mock).len(), read(&core, "\\a.txt"), read(&core, &copy)),
        (2, b"theirs".to_vec(), b"m2".to_vec())
    );
}

/// Cloud Files keeps the versions itself and asks the server before it renames.
#[test]
fn a_synced_drive_judges_by_its_own_notes() {
    let (mock, core, _d) = setup();
    core.follow_changes();
    save(&core, "\\a.txt", b"a");
    save(&core, "\\c.txt", b"c");
    core.rename("\\a.txt", "\\b.txt").unwrap();
    someone_else_saved(&mock, &core, &mock.find(None, "b.txt").unwrap(), b"newer");
    core.rename("\\c.txt", "\\b.txt").unwrap();
    assert_eq!((names(&mock), read(&core, "\\b.txt")), (vec!["b.txt".to_string()], b"c".to_vec()));
}

/// Deleting a file does not mean having read it: when that is refused, the new file that is still
/// open here goes beside the one that someone else has made.
#[test]
fn a_refused_delete_does_not_make_theirs_seen() {
    let (mock, core, _d) = setup();
    let new = Arc::new(core.create("\\a.txt", false).unwrap().opened_by(EDITOR));
    core.write_by(&new, EDITOR, Some(0), b"mine", false).unwrap();
    elsewhere::put(&mock, "theirs", None, "a.txt", false, b"theirs");
    core.invalidate_all();
    mock.fail(true);
    assert!(core.remove("\\a.txt", std::slice::from_ref(&new)).is_err());
    mock.fail(false);
    core.cleanup(&new);
    core.close(&new);
    assert_eq!((mock.bytes("theirs"), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
}

/// Two programs write to one new file, and it is saved: as a new one, or over the old one that was
/// renamed to a backup. The second one has seen that and nothing newer.
#[test]
fn a_second_program_in_a_new_file_knows_what_it_was_saved_as() {
    for (backup, changed) in [(false, true), (false, false), (true, true), (true, false)] {
        let (mock, core, _d) = setup();
        if backup {
            save(&core, "\\a.txt", b"old");
            core.rename("\\a.txt", "\\a.tmp").unwrap();
        }
        let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
        assert_eq!(core.is_current(&new, "\\a.txt", OTHER), Ok(true));
        core.write_by(&new, OTHER, Some(0), b"one", false).unwrap();
        core.save(&new).unwrap();
        let id = mock.find(None, "a.txt").unwrap();
        if changed {
            someone_else_saved(&mock, &core, &id, b"theirs");
        }
        write_as(&core, "\\a.txt", OTHER, b"two");
        let (there, copy) = if changed { ("theirs", Some(b"two".to_vec())) } else { ("two", None) };
        assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (there.into(), copy), "{backup} {changed}");
    }
}

/// A colleague deleted the file, a program here makes it anew, and that arrives only later.
#[test]
fn a_file_made_anew_after_it_was_deleted_is_known_to_all_here() {
    let (mock, core, dir) = setup();
    save(&core, "\\a.txt", b"v1");
    [EDITOR, OTHER].iter().for_each(|by| assert_eq!(read_as(&core, "\\a.txt", *by), b"v1"));
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    core.invalidate_all();
    mock.fail(true);
    let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&new, EDITOR, Some(0), b"v2", false).unwrap();
    core.cleanup(&new);
    core.close(&new);
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!((names(&mock), kept(&dir)), (vec!["a.txt".to_string()], 0));
    for (by, data) in [(EDITOR, b"v3"), (OTHER, b"v4")] {
        write_as(&core, "\\a.txt", by, data);
        assert_eq!(names(&mock), ["a.txt"], "program {by}");
    }
    assert_eq!(mock.bytes(&mock.find(None, "a.txt").unwrap()), b"v4");
}

/// It opened a new file that was still to be sent. That arrives, and then someone else saves; or
/// they make one of that name before.
#[test]
fn a_waiting_new_file_that_is_open_does_not_replace_theirs() {
    for (theirs_first, renames) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mock, core, _d) = setup();
        mock.fail(true);
        save(&core, "\\a.txt", b"mine");
        assert_eq!(read_as(&core, "\\a.txt", EDITOR), b"mine");
        mock.fail(false);
        if theirs_first {
            elsewhere::put(&mock, "theirs", None, "a.txt", false, b"theirs");
        }
        core.invalidate_all();
        core.retry_unsaved();
        let id = mock.find(None, "a.txt").unwrap();
        if !theirs_first {
            someone_else_saved(&mock, &core, &id, b"theirs");
        }
        if renames {
            save(&core, "\\new.tmp", b"mine too");
            core.rename_by("\\new.tmp", "\\a.txt", EDITOR, true).unwrap();
        } else {
            write_as(&core, "\\a.txt", EDITOR, b"mine too");
        }
        let texts: Vec<_> = names(&mock).iter().map(|name| mock.bytes(&mock.find(None, name).unwrap())).collect();
        assert!(texts.contains(&b"theirs".to_vec()) && texts.contains(&b"mine too".to_vec()), "{texts:?}");
        assert_eq!(mock.bytes(&id), b"theirs", "{theirs_first} {renames}");
    }
}

/// The server moved the program's own earlier copy to the trash for the new one, and was gone then.
#[test]
fn a_conflicted_copy_comes_back_after_a_failed_rename() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    read_as(&core, "\\a.txt", EDITOR);
    someone_else_saved(&mock, &core, &mock.find(None, "a.txt").unwrap(), b"theirs");
    write_as(&core, "\\a.txt", EDITOR, b"mine");
    save(&core, "\\new.txt", b"mine too");
    let server = mock.clone();
    *mock.deleted.lock().unwrap() = Some(Box::new(move || server.fail(true)));
    assert!(core.rename_by("\\new.txt", "\\a.txt", EDITOR, true).is_err());
    assert_eq!(conflicted_copy(&mock), None);
    mock.fail(false);
    core.retry_put_back();
    assert_eq!((conflicted_copy(&mock), names(&mock).len()), (Some(b"mine".to_vec()), 3));
}

/// Written anew after it was renamed to a backup name, while the folder could not be listed. The
/// program goes on with the version that is sent later.
#[test]
fn a_document_written_anew_during_an_outage_is_known() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    read_as(&core, "\\a.txt", EDITOR);
    core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
    let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&new, EDITOR, Some(0), b"v2", false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    core.cleanup(&new);
    core.close(&new);
    mock.list_fails.store(false, Ordering::Relaxed);
    core.retry_unsaved();
    write_as(&core, "\\a.txt", EDITOR, b"v3");
    assert_eq!((names(&mock), read_as(&core, "\\a.txt", OTHER)), (vec!["a.txt".to_string()], b"v3".to_vec()));
}

/// Sent again once the server takes saves.
fn send_kept(core: &Core) {
    lock(&core.unsaved.refused).clear();
    core.retry_unsaved();
}

/// Its program saw the first version, whoever else has seen the next one since: also `mv`, which
/// renamed that away.
#[test]
fn a_kept_save_does_not_replace_what_only_others_saw() {
    for (mover, reader) in [(OTHER, None), (OTHER, Some(OTHER)), (0, Some(0))] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        let id = mock.find(None, "a.txt").unwrap();
        let editor = if mover == 0 { 0 } else { EDITOR };
        read_as(&core, "\\a.txt", editor);
        mock.fail(true);
        write_as(&core, "\\a.txt", editor, b"mine");
        mock.fail(false);
        someone_else_saved(&mock, &core, &id, b"theirs");
        reader.into_iter().for_each(|by| assert_eq!(read_as(&core, "\\a.txt", by), b"theirs"));
        core.rename_by("\\a.txt", "\\a.tmp", mover, true).unwrap();
        send_kept(&core);
        assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())), "{mover}");
    }
}

/// The same for a document that the program renames away and writes anew while the server is away.
#[test]
fn a_document_written_anew_does_not_replace_what_only_others_saw() {
    let (mock, core, _d) = setup();
    let first = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&first, EDITOR, Some(0), b"v1", false).unwrap();
    core.cleanup(&first);
    core.close(&first);
    let id = mock.find(None, "a.txt").unwrap();
    someone_else_saved(&mock, &core, &id, b"theirs");
    read_as(&core, "\\a.txt", OTHER);
    core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
    let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&new, EDITOR, Some(0), b"mine", false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    core.cleanup(&new);
    core.close(&new);
    mock.list_fails.store(false, Ordering::Relaxed);
    send_kept(&core);
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
}

/// `mv log log.tmp; touch log; echo new >> log`: three programs, none of which read the file.
#[test]
fn a_file_renamed_away_and_made_anew_by_several_programs_is_that_one() {
    let (mock, core, _d) = setup();
    save(&core, "\\log.txt", b"old");
    let id = mock.find(None, "log.txt").unwrap();
    core.rename_by("\\log.txt", "\\log.tmp", 11, true).unwrap();
    let new = core.create("\\log.txt", false).unwrap().opened_by(12);
    core.cleanup(&new);
    core.close(&new);
    let new = core.open_by("\\log.txt", 13).unwrap();
    core.write_by(&new, 13, None, b"new", false).unwrap();
    core.cleanup(&new);
    core.close(&new);
    assert_eq!((names(&mock), mock.bytes(&id)), (vec!["log.txt".to_string()], b"new".to_vec()));
    assert_eq!(read_as(&core, "\\log.tmp", 14), b"old");
}

/// The server answers again, but refuses the first try.
#[test]
fn a_document_written_anew_is_known_after_a_second_refusal() {
    for writer in [EDITOR, OTHER] {
        let (mock, core, _d) = setup();
        save(&core, "\\a.txt", b"v1");
        read_as(&core, "\\a.txt", EDITOR);
        core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
        let new = core.create("\\a.txt", false).unwrap().opened_by(writer);
        core.cleanup(&new);
        core.close(&new);
        let new = core.open_by("\\a.txt", writer).unwrap();
        core.write_by(&new, writer, Some(0), b"v2", false).unwrap();
        mock.list_fails.store(true, Ordering::Relaxed);
        core.cleanup(&new);
        core.close(&new);
        mock.list_fails.store(false, Ordering::Relaxed);
        mock.fail(true);
        send_kept(&core);
        mock.fail(false);
        send_kept(&core);
        write_as(&core, "\\a.txt", writer, b"v3");
        let now = (names(&mock), read_as(&core, "\\a.txt", 9));
        assert_eq!(now, (vec!["a.txt".to_string()], b"v3".to_vec()), "{writer}");
    }
}

/// The kept save of the document arrives after that was renamed away: what is new there is no
/// conflict with this computer's own save.
#[test]
fn a_file_made_anew_after_a_kept_save_arrived_is_that_one() {
    let (mock, core, _d) = setup();
    save(&core, "\\a.txt", b"v1");
    read_as(&core, "\\a.txt", EDITOR);
    mock.fail(true);
    write_as(&core, "\\a.txt", EDITOR, b"v2");
    mock.fail(false);
    core.rename_by("\\a.txt", "\\a.tmp", 11, true).unwrap();
    send_kept(&core);
    let new = core.create("\\a.txt", false).unwrap().opened_by(12);
    core.write_by(&new, 12, Some(0), b"v3", false).unwrap();
    core.cleanup(&new);
    core.close(&new);
    assert_eq!((names(&mock), read_as(&core, "\\a.txt", 9)), (vec!["a.txt".to_string()], b"v3".to_vec()));
}

/// A file written by `by` from start to end.
fn write_new(core: &Core, path: &str, by: u32, data: &[u8]) {
    let new = core.create(path, false).unwrap().opened_by(by);
    core.write_by(&new, by, Some(0), data, false).unwrap();
    core.cleanup(&new);
    core.close(&new);
}

/// The drive as it is after the app was started again.
fn started_again(mock: &Arc<Mock>, dir: &tempdir::Dir) -> Core {
    Core::new(mock.clone(), dir.0.clone(), true).unwrap()
}

/// A script that writes `r.tmp` and moves it over `r.txt`, as often as it runs.
#[test]
fn a_temporary_file_replaces_what_nobody_here_opened() {
    let (mock, core, dir) = setup();
    save(&core, "\\r.txt", b"old");
    let id = mock.find(None, "r.txt").unwrap();
    let core = started_again(&mock, &dir);
    for run in 0..3 {
        write_new(&core, "\\r.tmp", 20 + run, format!("new {run}").as_bytes());
        core.rename_by("\\r.tmp", "\\r.txt", 30 + run, true).unwrap();
        assert_eq!((names(&mock), mock.bytes(&id)), (vec!["r.txt".to_string()], format!("new {run}").into_bytes()));
    }
    // Not what someone saved after the folder was listed.
    let core = started_again(&mock, &dir);
    write_new(&core, "\\r.tmp", 41, b"mine");
    core.resolve("\\r.txt").unwrap();
    someone_else_saves(&mock, &id, b"theirs");
    core.rename_by("\\r.tmp", "\\r.txt", 42, true).unwrap();
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
}

/// The writer goes by what it saw itself, not by what the program did that renamed the file.
#[test]
fn a_writer_goes_by_what_it_saw_itself() {
    let (mock, core, _d) = setup();
    write_new(&core, "\\a.txt", EDITOR, b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    someone_else_saved(&mock, &core, &id, b"theirs");
    read_as(&core, "\\a.txt", OTHER);
    core.rename_by("\\a.txt", "\\a.tmp", OTHER, true).unwrap();
    write_new(&core, "\\a.txt", EDITOR, b"mine");
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
}

/// One that never saw it goes by the program that renamed it, not by the last one that read it.
#[test]
fn a_new_writer_goes_by_what_the_renaming_program_saw() {
    let (mock, core, _d) = setup();
    write_new(&core, "\\a.txt", EDITOR, b"v1");
    let id = mock.find(None, "a.txt").unwrap();
    someone_else_saved(&mock, &core, &id, b"theirs");
    read_as(&core, "\\a.txt", OTHER);
    core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
    write_new(&core, "\\a.txt", 9, b"mine");
    assert_eq!((mock.bytes(&id), conflicted_copy(&mock)), (b"theirs".to_vec(), Some(b"mine".to_vec())));
}

/// Refused again after it was known what it is a save of, it still ends with the next save.
#[test]
fn a_later_save_ends_one_refused_twice() {
    let (mock, core, dir) = setup();
    write_new(&core, "\\a.txt", EDITOR, b"v1");
    core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
    let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&new, EDITOR, Some(0), b"v2", false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    core.cleanup(&new);
    core.close(&new);
    mock.list_fails.store(false, Ordering::Relaxed);
    mock.fail(true);
    send_kept(&core);
    write_as(&core, "\\a.txt", EDITOR, b"v3");
    assert_eq!(kept(&dir), 1);
    mock.fail(false);
    send_kept(&core);
    assert_eq!((names(&mock), read_as(&core, "\\a.txt", 9)), (vec!["a.txt".to_string()], b"v3".to_vec()));
}

/// Renamed while its folder is listed to send it, a kept save is no save of the old name's file.
#[test]
fn a_kept_save_renamed_as_it_is_sent_goes_to_its_new_name() {
    let (mock, core, _d) = setup();
    let core = Arc::new(core);
    write_new(&core, "\\a.txt", EDITOR, b"v1");
    core.rename_by("\\a.txt", "\\a.tmp", EDITOR, true).unwrap();
    let new = core.create("\\a.txt", false).unwrap().opened_by(EDITOR);
    core.write_by(&new, EDITOR, Some(0), b"v2", false).unwrap();
    mock.list_fails.store(true, Ordering::Relaxed);
    core.cleanup(&new);
    core.close(&new);
    mock.list_fails.store(false, Ordering::Relaxed);
    core.resolve("\\a.txt").unwrap();
    let renaming = core.clone();
    *mock.listed.lock().unwrap() = Some(Box::new(move || {
        renaming.rename_by("\\a.txt", "\\b.txt", EDITOR, true).unwrap();
    }));
    send_kept(&core);
    send_kept(&core);
    assert_eq!(read_as(&core, "\\b.txt", EDITOR), b"v2");
    assert_eq!(read_as(&core, "\\a.tmp", EDITOR), b"v1");
}

/// Another program read what the server has, so its save does not hold the one that waits.
#[test]
fn a_kept_save_outlives_a_replace_by_who_did_not_see_it() {
    for new in ["\\notes.tmp", "\\new.txt"] {
        for read in [true, false] {
            let (mock, core, _d) = setup();
            save(&core, "\\notes.txt", b"first");
            assert_eq!(read_as(&core, "\\notes.txt", EDITOR), b"first");
            mock.fail(true);
            write_as(&core, "\\notes.txt", EDITOR, b"first, edited");
            mock.fail(false);
            if read {
                assert_eq!(read_as(&core, "\\notes.txt", OTHER), b"first");
            }
            write_new(&core, new, OTHER, b"FIRST");
            core.rename_by(new, "\\notes.txt", OTHER, true).unwrap();
            send_kept(&core);
            let mut there: Vec<_> = names(&mock).iter().map(|n| mock.bytes(&mock.find(None, n).unwrap())).collect();
            there.sort();
            let edited = read.then(|| b"first, edited".to_vec());
            assert_eq!(there, [b"FIRST".to_vec()].into_iter().chain(edited).collect::<Vec<_>>(), "{new} {read}");
            assert_eq!(mock.bytes(&mock.find(None, "notes.txt").unwrap()), b"FIRST", "{new} {read}");
        }
    }
}

/// What is on the server, in the order of its text.
fn texts(mock: &Mock) -> Vec<String> {
    let text = |name: &String| String::from_utf8(mock.bytes(&mock.find(None, name).unwrap())).unwrap();
    let mut there: Vec<_> = names(mock).iter().map(text).collect();
    there.sort();
    there
}

/// The server has `one`, and a program's save of `two` waits here.
fn with_a_kept_save(path: &str) -> (Arc<Mock>, Core, tempdir::Dir) {
    let (mock, core, dir) = setup();
    save(&core, path, b"one");
    assert_eq!(read_as(&core, path, EDITOR), b"one");
    mock.fail(true);
    write_as(&core, path, EDITOR, b"two");
    mock.fail(false);
    (mock, core, dir)
}

/// It arrives after another program has read what was there before.
#[test]
fn a_kept_save_that_has_arrived_is_news_to_who_read_before() {
    for (reader, writer) in [(OTHER, OTHER), (EDITOR, EDITOR), (0, 0), (OTHER, OTHER + 1)] {
        for new in [Some("\\doc.tmp"), Some("\\new.txt"), None] {
            let case = format!("read by {reader}, saved by {writer} through {new:?}");
            // One that never read the file means to replace it.
            if reader != writer && new != Some("\\doc.tmp") {
                continue;
            }
            let (mock, core, _d) = with_a_kept_save("\\doc.txt");
            assert_eq!(read_as(&core, "\\doc.txt", reader), b"one", "{case}");
            send_kept(&core);
            assert_eq!(texts(&mock), ["two"], "{case}");
            match new {
                Some(new) => {
                    write_new(&core, new, writer, b"one, and more");
                    core.rename_by(new, "\\doc.txt", writer, true).unwrap();
                }
                None => write_as(&core, "\\doc.txt", writer, b"one, and more"),
            }
            assert_eq!(texts(&mock), ["one, and more", "two"], "{case}");
        }
    }
}

/// Who saved it, or reads it once it is there, goes on in the same file.
#[test]
fn a_kept_save_that_has_arrived_is_no_news_to_who_made_it() {
    for by in [EDITOR, OTHER] {
        let (mock, core, _d) = with_a_kept_save("\\doc.txt");
        if by == OTHER {
            assert_eq!(read_as(&core, "\\doc.txt", OTHER), b"one");
        }
        send_kept(&core);
        if by == OTHER {
            assert_eq!(read_as(&core, "\\doc.txt", OTHER), b"two");
        }
        write_as(&core, "\\doc.txt", by, b"three");
        assert_eq!(texts(&mock), ["three"], "{by}");
        write_new(&core, "\\doc.tmp", by, b"four");
        core.rename_by("\\doc.tmp", "\\doc.txt", by, true).unwrap();
        assert_eq!(texts(&mock), ["four"], "{by}");
    }
}

/// As vim saves: the document becomes a backup, is written anew, and the backup is deleted.
#[test]
fn a_kept_save_does_not_go_with_the_backup_of_who_did_not_see_it() {
    for (by, arrives) in [(OTHER, false), (OTHER, true), (EDITOR, false), (EDITOR, true)] {
        let (mock, core, _d) = with_a_kept_save("\\doc.txt");
        if by == OTHER {
            assert_eq!(read_as(&core, "\\doc.txt", by), b"one");
        }
        if arrives {
            send_kept(&core);
        }
        core.rename_by("\\doc.txt", "\\doc.txt~", by, true).unwrap();
        write_new(&core, "\\doc.txt", by, b"one, and more");
        delete(&core, "\\doc.txt~");
        send_kept(&core);
        let expected: &[&str] = if by == OTHER { &["one, and more", "two"] } else { &["one, and more"] };
        assert_eq!(texts(&mock), expected, "{by}, arrives: {arrives}");
        assert_eq!(mock.bytes(&mock.find(None, "doc.txt").unwrap()), b"one, and more");
        assert!(!names(&mock).contains(&"doc.txt~".to_string()), "{:?}", names(&mock));
    }
}

/// A delete that got no answer leaves open whether the save is wanted.
#[test]
fn a_kept_save_outlives_a_failed_delete_and_a_replace() {
    let (mock, core, _d) = with_a_kept_save("\\doc.txt");
    let opened = core.open("\\doc.txt").unwrap();
    mock.fail(true);
    assert!(core.delete(&opened).is_err());
    core.close(&opened);
    mock.fail(false);
    assert_eq!(read_as(&core, "\\doc.txt", OTHER), b"one");
    write_new(&core, "\\doc.tmp", OTHER, b"one, and more");
    core.rename_by("\\doc.tmp", "\\doc.txt", OTHER, true).unwrap();
    send_kept(&core);
    send_kept(&core);
    assert_eq!(texts(&mock), ["one, and more", "two"]);
}

/// A save that is no version of the file waits here, as someone else has saved that or made it:
/// it does not go with what the next program renames away and writes anew.
#[test]
fn a_waiting_conflicted_copy_outlives_a_save_through_a_backup() {
    for (is_new, reads) in [(false, true), (true, true), (false, false), (true, false)] {
        for way in ["word", "\\doc.txt.tmp", "\\doc.txt~", "\\doc.bak", "away"] {
            let case = format!("new: {is_new}, reads: {reads}, {way}");
            let (mock, core, _d) = setup();
            if is_new {
                mock.fail(true);
                write_new(&core, "\\doc.txt", EDITOR, b"waits");
                mock.fail(false);
                elsewhere::put(&mock, "theirs", None, "doc.txt", false, b"theirs");
                core.invalidate_all();
            } else {
                save(&core, "\\doc.txt", b"one");
                assert_eq!(read_as(&core, "\\doc.txt", EDITOR), b"one");
                someone_else_saved(&mock, &core, &mock.find(None, "doc.txt").unwrap(), b"theirs");
                core.resolve("\\doc.txt").unwrap();
                mock.fail(true);
                write_as(&core, "\\doc.txt", EDITOR, b"waits");
                mock.fail(false);
            }
            if reads {
                assert_eq!(read_as(&core, "\\doc.txt", OTHER), b"theirs", "{case}");
            }
            match way {
                "word" => {
                    write_new(&core, "\\new.tmp", OTHER, b"second");
                    core.rename_by("\\doc.txt", "\\old.tmp", OTHER, true).unwrap();
                    core.rename_by("\\new.tmp", "\\doc.txt", OTHER, true).unwrap();
                    delete(&core, "\\old.tmp");
                }
                "away" => {
                    core.rename_by("\\doc.txt", "\\away.txt", OTHER, true).unwrap();
                    assert!(core.resolve("\\doc.txt").unwrap().is_none(), "{case}");
                    write_as(&core, "\\away.txt", OTHER, b"second");
                }
                backup => {
                    core.rename_by("\\doc.txt", backup, OTHER, true).unwrap();
                    assert!(core.resolve("\\doc.txt").unwrap().is_none(), "{case}");
                    write_new(&core, "\\doc.txt", OTHER, b"second");
                    delete(&core, backup);
                }
            }
            send_kept(&core);
            if !reads {
                assert!(texts(&mock).contains(&"waits".to_string()), "{case}: {:?}", texts(&mock));
                continue;
            }
            assert_eq!(texts(&mock), ["second", "waits"], "{case}");
            let name = if way == "away" { "away.txt" } else { "doc.txt" };
            assert_eq!(mock.bytes(&mock.find(None, name).unwrap()), b"second", "{case}");
            assert_eq!(conflicted_copy(&mock), Some(b"waits".to_vec()), "{case}: {:?}", names(&mock));
        }
    }
}

/// Emacs renames the document to a backup, which stays, and writes it anew. `sed -i.bak` renames
/// what it wrote before to the document's name.
#[test]
fn who_read_a_file_that_was_made_anew_beside_its_backup_does_not_replace_theirs() {
    for (made, backup) in [(None, "\\doc.txt~"), (Some("\\sed1"), "\\doc.bak"), (Some("\\sed1.tmp"), "\\doc.bak")] {
        for through in [None, Some("\\new.txt")] {
            for they_save in [true, false] {
                let case = format!("{made:?} {through:?} {they_save}");
                let (mock, core, _d) = setup();
                save(&core, "\\doc.txt", b"one");
                assert_eq!(read_as(&core, "\\doc.txt", EDITOR), b"one");
                if let Some(made) = made {
                    write_new(&core, made, OTHER, b"two");
                }
                core.rename_by("\\doc.txt", backup, OTHER, true).unwrap();
                match made {
                    Some(made) => core.rename_by(made, "\\doc.txt", OTHER, true).unwrap(),
                    None => write_new(&core, "\\doc.txt", OTHER, b"two"),
                }
                if they_save {
                    someone_else_saved(&mock, &core, &mock.find(None, "doc.txt").unwrap(), b"theirs");
                }
                match through {
                    Some(new) => {
                        write_new(&core, new, EDITOR, b"mine");
                        core.rename_by(new, "\\doc.txt", EDITOR, true).unwrap();
                    }
                    None => write_as(&core, "\\doc.txt", EDITOR, b"mine"),
                }
                let expected: &[&str] = if they_save { &["mine", "one", "theirs"] } else { &["mine", "one"] };
                assert_eq!(texts(&mock), expected, "{case}");
                let now = mock.bytes(&mock.find(None, "doc.txt").unwrap());
                assert_eq!(now, if they_save { b"theirs".to_vec() } else { b"mine".to_vec() }, "{case}");
            }
        }
    }
}

/// Two programs save over what neither has seen, within one minute: the names of both would be the same.
#[test]
fn a_waiting_conflicted_copy_outlives_another_of_the_same_minute() {
    for new in ["\\doc.new", "\\new.tmp"] {
        let (mock, core, _d) = setup();
        save(&core, "\\doc.txt", b"one");
        for by in [EDITOR, OTHER] {
            assert_eq!(read_as(&core, "\\doc.txt", by), b"one");
        }
        someone_else_saved(&mock, &core, &mock.find(None, "doc.txt").unwrap(), b"theirs");
        core.resolve("\\doc.txt").unwrap();
        mock.fail(true);
        write_as(&core, "\\doc.txt", EDITOR, b"mine");
        mock.fail(false);
        write_new(&core, new, OTHER, b"second");
        core.rename_by("\\doc.txt", "\\doc.txt.tmp", OTHER, true).unwrap();
        core.rename_by(new, "\\doc.txt", OTHER, true).unwrap();
        send_kept(&core);
        assert_eq!(texts(&mock), ["mine", "second", "theirs"], "{new}");
        let twice = |name: &String| name.matches("conflicted copy").count() > 1;
        assert!(!names(&mock).iter().any(twice), "{new}: {:?}", names(&mock));
    }
}

/// Nobody here deleted the file that the waiting save belongs to.
#[test]
fn a_kept_save_of_a_file_deleted_elsewhere_outlives_another_of_its_name() {
    for new in ["\\new.txt", "\\new.tmp"] {
        for unsent in [false, true] {
            let (mock, core, _d) = with_a_kept_save("\\doc.txt");
            mock.delete(&mock.find(None, "doc.txt").unwrap()).unwrap();
            core.invalidate_all();
            mock.fail(unsent);
            write_new(&core, new, OTHER, b"another");
            mock.fail(false);
            core.rename_by(new, "\\doc.txt", OTHER, true).unwrap();
            for _ in 0..3 {
                send_kept(&core);
            }
            assert_eq!(texts(&mock), ["another", "two"], "{new}, unsent: {unsent}");
        }
    }
}

/// It was renamed long ago, and another file has its old name.
#[test]
fn a_kept_save_goes_with_a_file_that_is_no_backup() {
    let (mock, core, _d) = setup();
    save(&core, "\\doc.txt", b"one");
    core.rename_by("\\doc.txt", "\\old.txt", EDITOR, true).unwrap();
    write_new(&core, "\\doc.txt", EDITOR, b"another");
    assert_eq!(read_as(&core, "\\old.txt", EDITOR), b"one");
    mock.fail(true);
    write_as(&core, "\\old.txt", EDITOR, b"two");
    mock.fail(false);
    assert_eq!(read_as(&core, "\\old.txt", OTHER), b"one");
    delete(&core, "\\old.txt");
    send_kept(&core);
    assert_eq!(texts(&mock), ["another"]);
}

/// A program saves as vim does (`~`), as `sed -i` does, or as that does with a backup (`.bak`).
fn save_like(core: &Core, how: &str, by: u32, data: &[u8]) {
    if how != "~" {
        write_new(core, "\\sed1", by, data);
    }
    if how != "sed" {
        core.rename_by("\\doc.txt", &format!("\\doc.txt{how}"), by, true).unwrap();
    }
    if how == "~" {
        write_new(core, "\\doc.txt", by, data);
        delete(core, "\\doc.txt~");
    } else {
        core.rename_by("\\sed1", "\\doc.txt", by, true).unwrap();
    }
}

/// The other program had read what someone else saved before it made the file anew. This one had not.
#[test]
fn who_read_an_older_version_does_not_replace_a_file_made_anew_from_theirs() {
    let ways: [&[&str]; 7] =
        [&["~"], &["sed"], &[".bak"], &["sed", ".bak"], &[".bak", "~"], &["~", "sed"], &["~", ".bak", "~"]];
    for (ways, they_save, in_place) in ways.iter().flat_map(|w| [(w, true, true), (w, true, false), (w, false, true)]) {
        let case = format!("{ways:?} {they_save} {in_place}");
        let (mock, core, _d) = setup();
        save(&core, "\\doc.txt", b"one");
        assert_eq!(read_as(&core, "\\doc.txt", EDITOR), b"one");
        if they_save {
            someone_else_saved(&mock, &core, &mock.find(None, "doc.txt").unwrap(), b"theirs");
        }
        read_as(&core, "\\doc.txt", OTHER);
        ways.iter().for_each(|how| save_like(&core, how, OTHER, b"two"));
        if in_place {
            write_as(&core, "\\doc.txt", EDITOR, b"mine");
        } else {
            write_new(&core, "\\new.txt", EDITOR, b"mine");
            core.rename_by("\\new.txt", "\\doc.txt", EDITOR, true).unwrap();
        }
        let now = mock.bytes(&mock.find(None, "doc.txt").unwrap());
        assert_eq!(now, if they_save { b"two" } else { &b"mine"[..] }, "{case}");
        let copies: Vec<_> = names(&mock).into_iter().filter(|name| name.contains("conflicted copy")).collect();
        assert_eq!(copies.len(), usize::from(they_save), "{case}: {copies:?}");
        assert!(copies.iter().all(|name| mock.bytes(&mock.find(None, name).unwrap()) == b"mine"), "{case}");
    }
}

/// What left the name before is known by its new path, and no longer once a file there is deleted.
#[test]
fn what_was_renamed_away_goes_with_its_folder_and_is_forgotten_with_its_name() {
    let (mock, core, _d) = setup();
    core.create("\\F", true).unwrap();
    save(&core, "\\F\\doc.txt", b"one");
    assert_eq!(read_as(&core, "\\F\\doc.txt", EDITOR), b"one");
    let folder = mock.find(None, "F");
    someone_else_saved(&mock, &core, &mock.find(folder.as_deref(), "doc.txt").unwrap(), b"theirs");
    core.rename_by("\\F\\doc.txt", "\\F\\doc.txt~", OTHER, true).unwrap();
    core.rename("\\F", "\\G").unwrap();
    write_new(&core, "\\G\\doc.txt", OTHER, b"two");
    write_as(&core, "\\G\\doc.txt", EDITOR, b"mine");
    assert_eq!(mock.bytes(&mock.find(folder.as_deref(), "doc.txt").unwrap()), b"two");

    save(&core, "\\a.txt", b"old");
    core.rename("\\a.txt", "\\b.txt").unwrap();
    save(&core, "\\a.txt", b"deleted");
    delete(&core, "\\a.txt");
    save(&core, "\\a.txt", b"one");
    assert_eq!(read_as(&core, "\\a.txt", EDITOR), b"one");
    // Deleted elsewhere, and made anew here.
    mock.delete(&mock.find(None, "a.txt").unwrap()).unwrap();
    core.invalidate_all();
    write_new(&core, "\\a.txt", OTHER, b"two");
    write_as(&core, "\\a.txt", EDITOR, b"mine");
    assert_eq!(names(&mock), ["G", "a.txt", "b.txt"]);
}

/// Its backup had what someone else saved, which the program never looked at.
#[test]
fn a_backup_put_back_after_a_refused_save_does_not_count_as_read() {
    let (mock, core, _d) = setup();
    save(&core, "\\doc.txt", b"one");
    assert_eq!(read_as(&core, "\\doc.txt", EDITOR), b"one");
    someone_else_saved(&mock, &core, &mock.find(None, "doc.txt").unwrap(), b"theirs");
    write_new(&core, "\\n.tmp", EDITOR, b"mine");
    core.rename_by("\\doc.txt", "\\o.tmp", EDITOR, true).unwrap();
    // The conflict is answered, and then the conflicted copy is refused.
    let server = Arc::downgrade(&mock);
    *mock.sending.lock().unwrap() = Some(Box::new(move || {
        let mock = server.upgrade().unwrap();
        *mock.sending.lock().unwrap() = Some(Box::new(move || server.upgrade().unwrap().fail(true)));
    }));
    core.rename_by("\\n.tmp", "\\doc.txt", EDITOR, true).unwrap_err();
    mock.fail(false);
    core.rename_by("\\o.tmp", "\\doc.txt", EDITOR, true).unwrap();
    assert_eq!((names(&mock), texts(&mock)), (vec!["doc.txt".to_string()], vec!["theirs".to_string()]));
    write_as(&core, "\\doc.txt", EDITOR, b"mine");
    assert_eq!(texts(&mock), ["mine", "theirs"]);
}

#[test]
fn a_conflicted_copy_that_conflicts_again_is_numbered() {
    let name = "doc (conflicted copy 2026-10-15 1946).txt";
    let path = &format!("\\{name}");
    // The answer to the second one may get lost: that is found again.
    for (through, lost) in [(None, false), (None, true), (Some("\\new.txt"), false), (Some("\\new.tmp"), false)] {
        let (mock, core, _d) = setup();
        save(&core, path, b"one");
        assert_eq!(read_as(&core, path, EDITOR), b"one");
        someone_else_saved(&mock, &core, &mock.find(None, name).unwrap(), b"theirs");
        if let Some(through) = through {
            write_new(&core, through, EDITOR, b"mine");
            core.rename_by(through, path, EDITOR, true).unwrap();
        } else {
            *mock.lost.lock().unwrap() = lost;
            write_as(&core, path, EDITOR, b"mine");
            send_kept(&core);
        }
        let numbered = "doc (conflicted copy 2026-10-15 1946) (2).txt";
        assert_eq!(names(&mock), [numbered, name], "{through:?}, lost: {lost}");
    }
}
