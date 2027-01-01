//! Only one save at a time makes the new file at a path: the server would number the second.

use std::sync::Mutex;
use std::time::Duration;

use super::{Core, lock};
use crate::paths;

#[derive(Default)]
pub(super) struct Making {
    /// The kept save that is being sent.
    kept: Option<String>,
    /// What programs are saving.
    saves: Vec<String>,
}

/// Dropped once the save has ended.
pub(super) struct Turn<'a> {
    making: &'a Mutex<Making>,
    path: String,
    kept: bool,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut making = lock(self.making);
        if self.kept {
            making.kept = None;
        } else if let Some(at) = making.saves.iter().position(|path| *path == self.path) {
            making.saves.swap_remove(at);
        }
    }
}

impl Core {
    /// A program's save. It goes first: the kept one is a part of it, or older.
    pub(super) fn save_at(&self, path: &str) -> Turn<'_> {
        lock(&self.making).saves.push(path.to_string());
        Turn { making: &self.making, path: path.to_string(), kept: false }
    }

    /// `None` while a program is saving the file.
    pub(super) fn send_kept_at(&self, path: &str) -> Option<Turn<'_>> {
        let mut making = lock(&self.making);
        if making.saves.iter().any(|save| paths::same_name(save, path)) {
            return None;
        }
        making.kept = Some(path.to_string());
        Some(Turn { making: &self.making, path: path.to_string(), kept: true })
    }

    /// What is sent by the path `from`, or by one in it, goes by `to` from now on.
    pub(super) fn move_kept_turn(&self, from: &str, to: &str) {
        let mut making = lock(&self.making);
        if let Some(kept) = making.kept.as_mut().filter(|kept| paths::is_at_or_under(kept, from)) {
            *kept = paths::moved(kept, from, to);
        }
    }

    /// Do `look` for a file on the server that a program saves, again for as long as a kept save
    /// of it is on its way there and `look` does not find it.
    pub(super) fn look_for<T, E>(&self, path: &str, look: impl Fn() -> Result<Option<T>, E>) -> Result<Option<T>, E> {
        loop {
            let on_its_way = lock(&self.making).kept.as_deref().is_some_and(|kept| paths::same_name(kept, path));
            let found = look()?;
            if found.is_some() || !on_its_way {
                return Ok(found);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
