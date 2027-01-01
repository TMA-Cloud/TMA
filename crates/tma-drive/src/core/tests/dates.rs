//! The times that programs see. The mock gives every file another one in each listing.

use super::*;

/// NFS still finds a file for a moment after it was closed, and shows its size to programs.
#[test]
fn a_closed_file_has_the_size_it_was_left_with() {
    let (_mock, core, _d) = setup();
    for path in ["\\a.txt", "\\a.tmp"] {
        save(&core, path, b"a lot");
        for (size, written) in [(0, None), (4, Some(b"four"))] {
            let handle = core.open(path).unwrap();
            core.set_size(&handle, 0).unwrap();
            if let Some(data) = written {
                core.write(&handle, 0, data, false, false).unwrap();
            }
            core.cleanup(&handle);
            assert_eq!(handle.size(), size, "{path}");
            core.close(&handle);
            assert_eq!(handle.size(), size, "{path}");
        }
    }
}

fn modified(core: &Core, path: &str) -> Timestamp {
    core.invalidate_all();
    core.resolve(path).unwrap().unwrap().modified
}

fn write(core: &Core, handle: &Handle, data: &[u8]) {
    core.write(handle, 0, data, false, false).unwrap();
}

/// Else vim and others take it for a change by someone else, and warn or refuse to save.
#[test]
fn a_saved_file_keeps_the_time_it_was_written() {
    let (mock, core, _d) = setup();
    for path in ["\\a.txt", "\\a.txt"] {
        let handle = core.open(path).or_else(|_| core.create(path, false)).unwrap();
        write(&core, &handle, b"mine");
        let written = handle.node().modified;
        core.cleanup(&handle);
        core.close(&handle);
        assert_eq!((written, written), (modified(&core, path), modified(&core, path)));
    }
    let before = modified(&core, "\\a.txt");
    core.rename("\\a.txt", "\\b.txt").unwrap();
    assert_eq!(modified(&core, "\\b.txt"), before);
    // Renamed over by an editor's temporary copy, too.
    let temporary = core.create("\\b.tmp", false).unwrap();
    write(&core, &temporary, b"again");
    let written = temporary.node().modified;
    core.cleanup(&temporary);
    core.close(&temporary);
    core.rename("\\b.tmp", "\\b.txt").unwrap();
    assert_eq!(modified(&core, "\\b.txt"), written);
    // Changed by someone else, it shows that.
    someone_else_saves(&mock, &mock.find(None, "b.txt").unwrap(), b"theirs");
    assert_ne!(modified(&core, "\\b.txt"), written);
}

/// `cp -p`, `touch -d` and rsync set the time, before the file is closed or after.
#[test]
fn a_time_that_a_program_set_stays() {
    let (mock, core, _d) = setup();
    let (first, second): (Timestamp, Timestamp) =
        ("2020-02-02T20:20:20.123Z".parse().unwrap(), "2021-01-01T00:00:00Z".parse().unwrap());
    let handle = core.create("\\a.txt", false).unwrap();
    write(&core, &handle, b"copied");
    core.set_time(&handle, first).unwrap();
    assert_eq!(handle.node().modified, first);
    core.cleanup(&handle);
    core.close(&handle);
    assert_eq!(modified(&core, "\\a.txt"), first);
    assert_eq!(mock.sent_at.lock().unwrap().unwrap(), first, "the server gets it as well");
    core.set_time_at("\\a.txt", second).unwrap();
    assert_eq!(modified(&core, "\\a.txt"), second);
    // Read by a program that keeps it open, it shows no other time.
    let handle = core.open("\\a.txt").unwrap();
    core.read(&handle, 0, &mut [0; 8]).unwrap();
    assert_eq!(handle.node().modified, second);
}

/// Also one that is only here yet: empty, a scratch file, or kept until the server takes it.
#[test]
fn a_file_that_is_only_here_can_be_dated() {
    let (mock, core, _d) = setup();
    let at: Timestamp = "2020-02-02T20:20:20Z".parse().unwrap();
    for (path, data) in [("\\empty.txt", &b""[..]), ("\\x.tmp", b"scratch"), ("\\kept.txt", b"kept")] {
        mock.fail(path == "\\kept.txt");
        let handle = core.create(path, false).unwrap();
        if !data.is_empty() {
            write(&core, &handle, data);
        }
        core.cleanup(&handle);
        core.close(&handle);
        core.set_time_at(path, at).unwrap();
        assert_eq!(modified(&core, path), at, "{path}");
    }
    mock.fail(false);
    core.retry_unsaved();
    assert_eq!((names(&mock), modified(&core, "\\kept.txt")), (vec!["kept.txt".to_string()], at));
}
