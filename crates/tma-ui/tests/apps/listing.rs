//! Moving around the listing: what it shows after a refresh, a refusal or a jump, and the keyboard in it.

use egui::{Key, Modifiers};
use tma_ui::HostKind;
use tma_ui::icons::ph;

use crate::server::{REFUSAL, Server, item};
use crate::window::Window;

const NONE: Modifiers = Modifiers::NONE;

/// The one selected item's name, read from the Rename dialog.
fn selected(window: &mut Window) -> String {
    window.see("1 selected");
    window.key(NONE, Key::F2);
    let dialog = window.places("Rename").into_iter().next().unwrap();
    let below = |r: &egui::Rect| r.top() > dialog.top() && r.top() < dialog.bottom() + 12.0;
    let name = window.lines().iter().find(|(_, r)| below(r) && (r.left() - dialog.left()).abs() < 4.0);
    let name = name.map(|(text, _)| text.clone()).unwrap();
    window.key(NONE, Key::Escape);
    name
}

/// `count` files named "0000.txt" and up, inside `parent`.
pub fn fill(server: &Server, count: usize, parent: Option<&str>) {
    let files = (0..count).map(|n| item(&format!("n{n}"), &format!("{n:04}.txt"), parent));
    server.state().files.extend(files);
}

#[test]
fn recent_files_open_after_a_look_at_the_trash() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Trash");
    window.see("Trash is empty");
    window.click("Dashboard");
    window.click("Budget.xlsx");
    window.until("the editor", |w| !w.computer.lock().unwrap().opened_urls.is_empty());
}

/// The listing shows a change before the server has made it, so a refusal must bring back what was there.
#[test]
fn a_refused_change_is_taken_back() {
    let server = Server::start();
    server.state().refused =
        vec!["POST /api/files/delete", "POST /api/files/move", "POST /api/files/star", "POST /api/files/trash/restore"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Backup.zip");
    window.key(NONE, Key::Delete);
    window.see("Move to trash?");
    window.key(NONE, Key::Enter);
    window.until("the refusal", |w| server.asked("POST /api/files/delete") && w.shows(REFUSAL));
    window.see("Backup.zip");

    window.click("Holiday.png");
    window.key(Modifiers::COMMAND, Key::X);
    window.double_click("Projects");
    window.see("Plan.docx");
    window.key(Modifiers::COMMAND, Key::V);
    window.until("the move", |_| server.asked("POST /api/files/move"));
    window.key(NONE, Key::Backspace);
    window.see("Holiday.png");

    window.right_click("Holiday.png");
    window.click("Add to Starred");
    window.until("the star", |_| server.asked("POST /api/files/star"));
    window.until("its star going out", |w| w.places(ph::fill::STAR).is_empty());

    let mut binned = item("binned", "Binned.txt", None);
    binned.deleted_at = Some(binned.modified);
    server.state().files.push(binned);
    window.click("Trash");
    window.right_click("Binned.txt");
    window.click("Restore");
    window.until("the restore", |_| server.asked("POST /api/files/trash/restore"));
    window.see("Binned.txt");
}

/// Go to the item `last`, pressing End again as long as pages are still coming.
fn go_to_end(window: &mut Window, last: &str) {
    for _ in 0..200 {
        window.key(NONE, Key::End);
        window.frames(12);
        if window.shows(last) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("{last} never came");
}

#[test]
fn the_end_of_a_page_stays_in_view_when_the_next_comes_at_once() {
    for grid in [false, true] {
        let server = Server::start();
        fill(&server, 450, None);
        server.state().held = vec!["GET /api/files 200"];
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.app.prefs.grid_view = grid;
        window.see("0000.txt");
        window.tap(NONE, Key::End);
        window.until("the next page's request", |_| server.pages() == 2);
        server.state().held.clear();
        std::thread::sleep(std::time::Duration::from_millis(100));
        window.frames(40);
        assert!(window.shows("0195.txt"), "grid {grid}: the selected item left the view");
        // That page did come: there is a new end to go to.
        window.key(NONE, Key::End);
        window.see("0395.txt");
    }
}

#[test]
fn a_refresh_keeps_every_page_that_was_loaded() {
    let server = Server::start();
    fill(&server, 450, None);
    let mut window = Window::signed_in(HostKind::Web, &server);
    go_to_end(&mut window, "0449.txt");
    let before = server.pages();
    window.key(NONE, Key::F5);
    window.until("the refresh", |_| server.pages() > before);
    window.frames(40);
    assert!(window.shows("0449.txt"), "the list is as long as it was");
    assert_eq!(selected(&mut window), "0449.txt");
}

/// Reading a long list takes longer than the time between two changes in a busy account.
#[test]
fn refreshes_that_keep_coming_let_one_finish() {
    let server = Server::start();
    fill(&server, 796, None);
    // The last page is still to come when the changes begin.
    server.state().held = vec!["GET /api/files 600"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    go_to_end(&mut window, "0595.txt");
    // Longer to read than the pause between a change and its refresh.
    server.state().page_time = std::time::Duration::from_millis(250);
    server.state().held.clear();
    let keep_changing = |window: &mut Window| {
        for _ in 0..120 {
            server.changed();
            window.frames(1);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    };
    server.state().files.retain(|f| f.id != "n590");
    keep_changing(&mut window);
    assert!(!window.shows("0590.txt"), "no refresh ever landed");
    // Scrolling on still gets its next page.
    window.key(NONE, Key::End);
    keep_changing(&mut window);
    window.key(NONE, Key::End);
    assert!(window.shows("0795.txt"), "the next page never came");
    // A change made while a refresh runs still shows, and then all is quiet.
    window.frames(60);
    let asked = server.pages();
    server.changed();
    window.until("a refresh on its way", |_| server.pages() > asked);
    server.state().files.retain(|f| f.id != "n794");
    server.changed();
    window.see_gone("0794.txt");
    let pass = |window: &mut Window| {
        for _ in 0..50 {
            window.frames(2);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        server.pages()
    };
    let quiet = pass(&mut window);
    assert_eq!(pass(&mut window), quiet);
}

/// A request that gets no answer must not keep the person from asking again.
#[test]
fn f5_does_not_wait_for_a_read_that_hangs() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.see("Budget.xlsx");
    server.state().held = vec!["GET /api/files"];
    for _ in 0..2 {
        let asked = server.pages();
        window.key(NONE, Key::F5);
        window.until("another request", |_| server.pages() > asked);
    }
}

#[test]
fn a_new_order_does_not_wait_for_a_refresh() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    server.state().held = vec!["GET /api/files"];
    window.key(NONE, Key::F5);
    crate::feel::press(&mut window, "Sort");
    window.click("Size");
    window.until("the list by size", |_| {
        server.state().requests.iter().any(|(r, _)| r.starts_with("GET /api/files?") && r.contains("sortBy=size"))
    });
}

/// A page the server refuses is asked for once, then when the person says so.
#[test]
fn a_page_that_does_not_come_can_be_asked_for_again() {
    for grid in [false, true] {
        let server = Server::start();
        fill(&server, 300, None);
        let mut window = Window::signed_in(HostKind::Web, &server);
        window.app.prefs.grid_view = grid;
        window.frames(5);
        server.state().refused = vec!["GET /api/files"];
        let before = server.pages();
        window.key(NONE, Key::End);
        window.see("0195.txt");
        window.see("Could not load more items");
        std::thread::sleep(std::time::Duration::from_millis(100));
        window.frames(40);
        assert_eq!(server.pages(), before + 1);

        server.state().refused.clear();
        for _ in 0..40 {
            window.key(NONE, Key::Tab);
            let on = window.context().memory(|m| m.focused());
            if on.is_some_and(|id| window.name(id) == "Try again") {
                break;
            }
        }
        window.key(NONE, Key::Enter);
        window.see_gone("Could not load more items");
        window.key(NONE, Key::End);
        window.see("0295.txt");
    }
}

#[test]
fn the_house_leads_to_my_files() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Starred");
    window.see("No starred items");
    window.click(ph::HOUSE);
    window.see("Budget.xlsx");
    // Uploads look at the open folder's names only while My Files is the section on screen.
    let path = std::env::temp_dir().join(format!("tma-ui-house-{}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    let file = path.join("Backup.zip");
    std::fs::write(&file, "newer").unwrap();
    window.drop_files(&[file]);
    window.click("Upload 1 file");
    window.see("A file with this name already exists");
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn show_in_folder_finds_a_file_far_down() {
    let server = Server::start();
    fill(&server, 700, Some("folder"));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.key(Modifiers::COMMAND, Key::K);
    window.type_text("0650");
    window.key(NONE, Key::Enter);
    window.right_click("0650.txt");
    window.click("Show in folder");
    window.see("0651.txt");
    assert!(window.shows("Projects"));
    assert_eq!(selected(&mut window), "0650.txt");
}

#[test]
fn show_in_folder_survives_a_refresh_and_a_new_order() {
    let server = Server::start();
    fill(&server, 700, Some("folder"));
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.key(Modifiers::COMMAND, Key::K);
    window.type_text("0650");
    window.key(NONE, Key::Enter);
    for sorting in [false, true] {
        window.see("Results for");
        window.see("0650.txt");
        server.state().held = vec!["GET /api/files"];
        window.right_click("0650.txt");
        let before = server.pages();
        window.click("Show in folder");
        window.until("the folder being read", |_| server.pages() > before);
        if sorting {
            crate::feel::press(&mut window, "Sort");
            window.click("Size");
        }
        window.key(NONE, Key::F5);
        server.state().held.clear();
        window.see("0651.txt");
        assert_eq!(selected(&mut window), "0650.txt");
        window.key(NONE, Key::Backspace);
    }
}

#[test]
fn show_in_folder_stays_put_when_the_folder_is_not_known() {
    let server = Server::start();
    server.state().refused = vec!["GET /api/files/inner/info"];
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.key(Modifiers::COMMAND, Key::K);
    window.type_text("plan");
    window.key(NONE, Key::Enter);
    window.right_click("Plan.docx");
    window.click("Show in folder");
    window.see(REFUSAL);
    window.frames(20);
    assert!(window.shows("Results for “plan”") && window.shows("Plan.docx"));
}

#[test]
fn a_folder_found_by_searching_knows_where_it_is() {
    let server = Server::start();
    server.state().files.extend([item("deep", "Archive", Some("folder")), item("old", "Old.txt", Some("deep"))]);
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.key(Modifiers::COMMAND, Key::K);
    window.type_text("archive");
    window.key(NONE, Key::Enter);
    window.see("Results for");
    window.double_click("Archive");
    window.see("Old.txt");
    window.see("Projects");
    window.key(Modifiers::ALT, Key::ArrowUp);
    window.see("Plan.docx");
}

#[test]
fn arrows_move_by_row_and_column_in_the_grid() {
    let server = Server::start();
    fill(&server, 30, None);
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.app.prefs.grid_view = true;
    window.frames(10);
    window.click("Projects");
    let per_row = {
        let top = window.places("Projects").last().unwrap().top();
        let names = ["Budget.xlsx", "Holiday.png", "Backup.zip", "0000.txt", "0001.txt", "0002.txt", "0003.txt"];
        1 + names.iter().filter(|n| window.places(n).iter().any(|r| (r.top() - top).abs() < 2.0)).count()
    };
    assert!((4..8).contains(&per_row), "{per_row} to a row");
    let first_below = format!("{:04}.txt", per_row - 4);
    window.key(NONE, Key::ArrowDown);
    assert_eq!(selected(&mut window), first_below);
    window.key(NONE, Key::ArrowRight);
    assert_eq!(selected(&mut window), format!("{:04}.txt", per_row - 3));
    window.key(NONE, Key::ArrowUp);
    assert_eq!(selected(&mut window), "Budget.xlsx");
    window.key(NONE, Key::ArrowLeft);
    assert_eq!(selected(&mut window), "Projects");
}

/// Escape belongs to an open menu first; the selection it acts on stays.
#[test]
fn escape_closes_the_menu_and_keeps_the_selection() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.right_click("Backup.zip");
    window.see("1 item selected");
    window.key(NONE, Key::Escape);
    window.see_gone("Get info");
    assert!(window.shows("1 selected"));
    window.key(NONE, Key::Escape);
    window.see_gone("1 selected");
}

/// The bar's and the header's menus close before the listing looks at the keyboard.
#[test]
fn escape_closes_the_menus_above_the_list_first() {
    let server = Server::start();
    let mut window = Window::signed_in(HostKind::Web, &server);
    window.click("Backup.zip");
    for (menu, entry) in [("Sort", "Date modified"), ("Account", "Sign out")] {
        crate::feel::press(&mut window, menu);
        window.see(entry);
        window.key(NONE, Key::Escape);
        window.see_gone(entry);
        assert!(window.shows("1 selected"), "Escape in the {menu} menu");
    }
    window.key(NONE, Key::Escape);
    window.see_gone("1 selected");
}

/// Entering a folder must not move the list, and its path is evenly spaced.
#[test]
fn the_bar_above_the_list_keeps_its_size() {
    let server = Server::start();
    server.state().files.insert(0, item("twin", "Projects", Some("folder")));
    let mut window = Window::signed_in(HostKind::Web, &server);
    let top = |window: &Window| window.places("Projects").last().unwrap().top();
    let at_root = top(&window);
    window.double_click("Projects");
    window.see("Plan.docx");
    window.frames(10);
    assert_eq!(top(&window), at_root);

    let house = *window.places(ph::HOUSE).last().unwrap();
    let chevrons = window.places(ph::CARET_RIGHT);
    let root = window.places("My Files").into_iter().max_by(|a, b| a.left().total_cmp(&b.left())).unwrap();
    let name = window.places("Projects").into_iter().next().unwrap();
    let gaps = [
        chevrons[0].left() - house.right(),
        root.left() - chevrons[0].right(),
        chevrons[1].left() - root.right(),
        name.left() - chevrons[1].right(),
    ];
    assert!(gaps.iter().all(|g| (g - gaps[0]).abs() < 1.5), "{gaps:?}");
}
