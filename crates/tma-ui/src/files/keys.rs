//! Keyboard and mouse-button navigation in the listing, as in a file manager:
//! arrows and paging move the selection (Shift extends it), typing a name's
//! first letters selects it, Backspace and the mouse's back button go back.

use egui::{Key, Modifiers, PointerButton, Ui};
use tma_core::Permission;

use super::actions::Action;
use super::{Browser, Place};
use crate::app::Main;

/// Letters typed within this many seconds build one name prefix.
const TYPE_AHEAD_SECS: f64 = 1.0;
const PAGE: usize = 10;

/// Where the keyboard is: the moving end of a range, or else the anchor.
fn current(b: &Browser) -> Option<usize> {
    let id = b.anchor.as_ref().or_else(|| b.selected.iter().next())?;
    let anchor = b.items.iter().position(|i| &i.id == id)?;
    let selected: Vec<usize> = (0..b.items.len()).filter(|&i| b.selected.contains(&b.items[i].id)).collect();
    Some(moving_end(anchor, &selected))
}

/// The end of a selected range away from its anchor. `selected` is in order; items picked
/// one by one form no range, and then the anchor, the last one clicked, counts.
fn moving_end(anchor: usize, selected: &[usize]) -> usize {
    match (selected.first(), selected.last()) {
        (Some(&first), Some(&last)) if last - first + 1 == selected.len() => match anchor {
            a if a == first => last,
            a if a == last => first,
            a => a,
        },
        _ => anchor,
    }
}

/// Move the selection to `index`; with `extend`, select the range from the anchor.
fn move_to(b: &mut Browser, index: usize, extend: bool) {
    let Some(item) = b.items.get(index) else { return };
    let id = item.id.clone();
    if extend && let Some(anchor) = b.anchor.clone().and_then(|a| b.items.iter().position(|i| i.id == a)) {
        b.selected = b.items[anchor.min(index)..=anchor.max(index)].iter().map(|i| i.id.clone()).collect();
    } else {
        b.select_only(&id);
    }
    // The anchor stays put while extending, so Shift+arrows grow and shrink the range.
    if !extend {
        b.anchor = Some(id);
    }
    b.scroll_to = Some(index);
}

fn type_ahead(b: &mut Browser, text: &str, now: f64) {
    if now - b.typed.1 > TYPE_AHEAD_SECS {
        b.typed.0.clear();
    }
    b.typed.0.push_str(&text.to_lowercase());
    b.typed.1 = now;
    let names: Vec<String> = b.items.iter().map(|i| i.name.to_lowercase()).collect();
    if let Some(index) = next_match(&names, current(b), &b.typed.0) {
        move_to(b, index, false);
    }
}

/// Which item typing selects, as in Explorer and Finder. One letter, or the same
/// letter pressed again however fast ("m", "mm", "mmm"), moves to the next name
/// starting with it, wrapping around; anything else ("mar") selects the first
/// name with that prefix from the current item on, so typing more refines it.
/// `names` are lowercase, like `typed`.
fn next_match(names: &[String], current: Option<usize>, typed: &str) -> Option<usize> {
    let mut letters = typed.chars();
    let first = letters.next()?;
    let repeated = letters.all(|c| c == first);
    let (prefix, start) = if repeated {
        (first.to_string(), current.map_or(0, |i| i + 1))
    } else {
        (typed.to_string(), current.unwrap_or(0))
    };
    let count = names.len();
    (0..count).map(|k| (start + k) % count).find(|&i| names[i].starts_with(&prefix))
}

/// The item `rows` below (or above) `at`, in the same column. Below a row's end the last item is
/// next; past the first or the last row there is nowhere to go.
fn vertical(at: usize, count: usize, per_row: usize, rows: isize) -> usize {
    let last_row = count.saturating_sub(1) / per_row;
    let row = (at / per_row).saturating_add_signed(rows).min(last_row);
    (row * per_row + at % per_row).min(count.saturating_sub(1))
}

/// `per_row` is how many items stand beside each other: 1 in the list, more in the grid.
pub fn handle(main: &mut Main, ui: &mut Ui, desktop: bool, per_row: usize, actions: &mut Vec<Action>) {
    let menu = main.browser.menu_open || egui::Popup::is_any_open(ui.ctx());
    // Nothing reaches the listing under a dialog, such as the desktop app's update card, or an open menu.
    if ui.ctx().memory(|m| m.top_modal_layer().is_some()) || menu {
        return;
    }
    // Mouse back and forward buttons work anywhere over the listing.
    let (back_button, forward_button) = ui
        .input(|i| (i.pointer.button_pressed(PointerButton::Extra1), i.pointer.button_pressed(PointerButton::Extra2)));
    if back_button {
        actions.push(Action::Back);
    }
    if forward_button {
        actions.push(Action::Forward);
    }
    // Shortcuts belong to the listing, not to a text field that has focus.
    if ui.ctx().text_edit_focused() || main.modal.is_some() || main.browser.conflicts.is_some() {
        return;
    }
    let selection = main.browser.selected_items();
    let trash = main.browser.place == Place::Trash;
    let folder = main.browser.place == Place::Folder;
    // A shortcut starts only what the menus offer this account.
    let user = &main.user;
    let can_delete = user.can(if trash { Permission::Purge } else { Permission::Delete });
    let can_copy = user.can(Permission::Upload) || (desktop && user.can(Permission::Download));
    let can_edit = user.can(Permission::Edit);
    let can_paste = super::paste::can_paste(user, &main.browser);
    let count = main.browser.items.len();
    let now = ui.input(|i| i.time);
    let grid = per_row > 1;
    let arrows = ui.input(|i| {
        let sideways = i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowRight);
        i.key_pressed(Key::ArrowUp) || i.key_pressed(Key::ArrowDown) || grid && sideways
    });
    if arrows {
        // egui would also move focus with the arrow, landing in the search field on the next press.
        ui.memory_mut(|m| {
            m.move_focus(egui::FocusDirection::None);
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }
    // After Tab, Enter presses the control it reached; it must not open the selected item too.
    let on_control = ui.memory(|m| m.focused().is_some());
    let mut typed = String::new();
    ui.input_mut(|i| {
        let b = &mut main.browser;
        let shift = i.modifiers.shift;
        if count > 0 {
            let at = current(b);
            let next = |rows: isize| at.map_or(0, |a| vertical(a, count, per_row, rows));
            let page = (PAGE / per_row).max(1) as isize;
            if i.key_pressed(Key::ArrowDown) {
                move_to(b, next(1), shift);
            }
            if i.key_pressed(Key::ArrowUp) {
                move_to(b, next(-1), shift);
            }
            if grid && !i.modifiers.alt && i.key_pressed(Key::ArrowRight) {
                move_to(b, at.map_or(0, |a| (a + 1).min(count - 1)), shift);
            }
            if grid && !i.modifiers.alt && i.key_pressed(Key::ArrowLeft) {
                move_to(b, at.map_or(0, |a| a.saturating_sub(1)), shift);
            }
            if i.key_pressed(Key::PageDown) {
                move_to(b, next(page), shift);
            }
            if i.key_pressed(Key::PageUp) {
                move_to(b, next(-page), shift);
            }
            if i.key_pressed(Key::Home) {
                move_to(b, 0, shift);
            }
            if i.key_pressed(Key::End) {
                move_to(b, count - 1, shift);
            }
        }
        if i.consume_key(Modifiers::COMMAND, Key::A) {
            b.selected = b.items.iter().map(|x| x.id.clone()).collect();
        }
        if i.consume_key(Modifiers::NONE, Key::F5) {
            actions.push(Action::Refresh);
        }
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            b.selected.clear();
        }
        if !selection.is_empty()
            && can_delete
            && (i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::COMMAND, Key::Backspace))
        {
            let ids = selection.iter().map(|x| x.id.clone()).collect();
            actions.push(if trash { Action::DeleteForever(ids) } else { Action::Trash(selection.clone()) });
        }
        if selection.len() == 1 && !trash && can_edit && i.consume_key(Modifiers::NONE, Key::F2) {
            actions.push(Action::Rename(selection[0].clone()));
        }
        if selection.len() == 1 && !on_control && i.consume_key(Modifiers::NONE, Key::Enter) {
            actions.push(Action::Open(selection[0].clone()));
        }
        if selection.len() == 1 && i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::I) {
            actions.push(Action::Info(selection[0].clone()));
        }
        if !selection.is_empty() && !trash && can_copy && i.consume_key(Modifiers::COMMAND, Key::C) {
            actions.push(Action::Clip(selection.iter().map(|x| x.id.clone()).collect(), false));
        }
        if !selection.is_empty() && folder && can_edit && i.consume_key(Modifiers::COMMAND, Key::X) {
            actions.push(Action::Clip(selection.iter().map(|x| x.id.clone()).collect(), true));
        }
        if can_paste && i.consume_key(Modifiers::COMMAND, Key::V) {
            actions.push(Action::Paste);
        }
        if i.consume_key(Modifiers::NONE, Key::Backspace) {
            actions.push(Action::Back);
        }
        if folder && !b.path.is_empty() && i.consume_key(Modifiers::ALT, Key::ArrowUp) {
            actions.push(Action::Crumb(b.path.len().checked_sub(2)));
        }
        // Plain letters and digits select by name; shortcuts with Ctrl or Alt do not.
        if !i.modifiers.command && !i.modifiers.alt {
            for event in &i.events {
                if let egui::Event::Text(text) = event
                    && text.chars().all(|c| !c.is_control())
                {
                    typed.push_str(text);
                }
            }
        }
    });
    if !typed.is_empty() && count > 0 {
        type_ahead(&mut main.browser, &typed, now);
    }
}

#[cfg(test)]
mod tests {
    use super::{moving_end, next_match, vertical};

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| n.to_lowercase()).collect()
    }

    #[test]
    fn a_range_moves_at_the_end_away_from_its_anchor() {
        assert_eq!(moving_end(2, &[2]), 2);
        assert_eq!(moving_end(2, &[2, 3, 4]), 4);
        assert_eq!(moving_end(4, &[2, 3, 4]), 2);
        // Picked one by one with Ctrl, or cleared with Escape: go on from the anchor.
        assert_eq!(moving_end(2, &[2, 5]), 2);
        assert_eq!(moving_end(2, &[]), 2);
    }

    #[test]
    fn up_and_down_stay_in_their_column() {
        // Eleven tiles, four to a row: rows of 4, 4 and 3.
        assert_eq!(vertical(1, 11, 4, 1), 5);
        assert_eq!(vertical(6, 11, 4, -1), 2);
        assert_eq!(vertical(7, 11, 4, 1), 10, "nothing right below: the last one");
        assert_eq!(vertical(9, 11, 4, 1), 9, "no row below");
        assert_eq!(vertical(2, 11, 4, -1), 2, "no row above");
        assert_eq!(vertical(1, 11, 4, 9), 9);
        // The list is a grid one item wide.
        assert_eq!((vertical(3, 5, 1, 1), vertical(4, 5, 1, 1), vertical(3, 5, 1, -10)), (4, 4, 0));
    }

    #[test]
    fn pressing_a_letter_again_moves_to_the_next_name_with_it() {
        let list = names(&["Alpha", "Marketing", "Notes", "Media", "mockup.png", "Zebra"]);
        // Fast presses build "m", "mm", "mmm": each still means "the next M".
        assert_eq!(next_match(&list, None, "m"), Some(1));
        assert_eq!(next_match(&list, Some(1), "mm"), Some(3));
        assert_eq!(next_match(&list, Some(3), "mmm"), Some(4));
        // Past the last one it wraps to the first.
        assert_eq!(next_match(&list, Some(4), "mmmm"), Some(1));
    }

    #[test]
    fn typing_more_letters_refines_from_the_current_name() {
        let list = names(&["Marketing", "Media", "Memo.txt"]);
        assert_eq!(next_match(&list, None, "m"), Some(0));
        // "me" keeps looking from the current item, so it lands on the first match.
        assert_eq!(next_match(&list, Some(0), "me"), Some(1));
        assert_eq!(next_match(&list, Some(1), "mem"), Some(2));
        assert_eq!(next_match(&list, Some(1), "mx"), None);
        assert_eq!(next_match(&[], None, "m"), None);
    }
}
