//! Names that Windows cannot hold, on a system that can.

use super::*;

fn elsewhere() -> (Arc<Mock>, Core, tempdir::Dir) {
    let (mock, dir) = (Arc::new(Mock::default()), tempdir::Dir::new());
    let core = Core::new(mock.clone(), dir.0.clone(), false).unwrap();
    (mock, core, dir)
}

/// Each name is the same here and on the server, so no two items can share one.
#[test]
fn every_name_the_server_takes_is_shown_and_made() {
    let (mock, core, _d) = elsewhere();
    core.create("\\Year: 26", true).unwrap();
    for name in
        ["Q3: plan?.txt", "CON", "dot.", "a*b", "\"quoted\" <1>|2.txt", " spaced ", "Q3\u{f03a} plan\u{f03f}.txt"]
    {
        let path = format!("\\Year: 26\\{name}");
        save(&core, &path, name.as_bytes());
        core.invalidate_all();
        assert!(mock.find(mock.find(None, "Year: 26").as_deref(), name).is_some(), "{name}");
        assert_eq!(read(&core, &path), name.as_bytes());
    }
    let folder = core.resolve("\\Year: 26").unwrap().unwrap();
    assert_eq!(core.children(&folder).unwrap().len(), 7);
    core.rename("\\Year: 26", "\\Year? 26").unwrap();
    assert_eq!(names(&mock), ["Year? 26"]);
}

#[test]
fn a_name_the_server_refuses_is_refused_here() {
    let (mock, core, _d) = elsewhere();
    save(&core, "\\a.txt", b"a");
    let (long, longest) = ("n".repeat(256), "n".repeat(255));
    for (name, err) in
        [("a\\b.txt", FsError::InvalidName), ("a\tb", FsError::InvalidName), (&long, FsError::NameTooLong)]
    {
        assert_eq!(core.check_name(name), Err(err), "{name}");
    }
    for (name, err) in [("a\tb", FsError::InvalidName), (long.as_str(), FsError::NameTooLong)] {
        assert_eq!(core.create(&format!("\\{name}"), false).map(|_| ()), Err(err.clone()));
        assert_eq!(core.rename("\\a.txt", &format!("\\{name}")), Err(err));
    }
    save(&core, &format!("\\{longest}"), b"b");
    assert_eq!(names(&mock), ["a.txt", &longest]);
}
