//! One app at a time on Windows: a second launch brings the running window
//! forward and exits, so two copies never fight over Cloud Drive. One that is closing
//! has no window any more: the second launch waits for its end and then starts.
#![expect(unsafe_code, reason = "a named mutex and window calls through Win32")]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
use windows::core::{HSTRING, w};

/// How long to wait for the mutex before looking again whether the other copy is closing.
const STEP: Duration = Duration::from_millis(100);
/// How long Windows may take to end a copy that has said it is done, which on a busy PC is a while.
const LEAVING: Duration = Duration::from_secs(10);

/// Held for the life of the process; Windows frees it when the process ends.
pub struct Guard(#[expect(dead_code, reason = "held only so Windows keeps the mutex until the process ends")] HANDLE);

/// `None` when another copy is running (its window has been brought forward).
/// If the check itself fails, this copy runs.
pub fn claim() -> Option<Guard> {
    // The demo profile has its own mutex, so it runs beside a real copy.
    let name = if crate::profile::is_demo() { "Local\\TMACloudDesktopDemo" } else { "Local\\TMACloudDesktop" };
    let marker = crate::closing::marker();
    let closing = || marker.as_deref().is_some_and(crate::closing::under_way);
    let guard = take(name, closing, || window().is_some());
    if guard.is_none() {
        focus_running();
    }
    guard
}

/// The mutex `name`, once no other copy holds it; `None` when one does and is not `closing`.
/// One that was closing is on its way out, unless a copy with a window has taken its place.
fn take(name: &str, closing: impl Fn() -> bool, has_window: impl Fn() -> bool) -> Option<Guard> {
    let name = HSTRING::from(name);
    // SAFETY: a named mutex with default security; `name` outlives the call.
    let Ok(mutex) = (unsafe { CreateMutexW(None, true, &name) }) else {
        return Some(Guard(HANDLE::default()));
    };
    // SAFETY: reads this thread's last error, set by the call just above.
    if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Some(Guard(mutex));
    }
    let started = Instant::now();
    let mut leaving: Option<Instant> = None;
    loop {
        if closing() && started.elapsed() < crate::closing::WAIT_LIMIT {
            leaving = Some(Instant::now());
        }
        // SAFETY: `mutex` is the handle opened above, which is never closed.
        let waited = unsafe { WaitForSingleObject(mutex, STEP.as_millis() as u32) };
        // Nobody releases it: a process that ends abandons it, which hands it on too.
        if waited == WAIT_OBJECT_0 || waited == WAIT_ABANDONED {
            return Some(Guard(mutex));
        }
        let since = leaving.map(|l| l.elapsed());
        if since.is_none_or(|s| s > LEAVING || s > STEP * 2 && has_window()) {
            return None;
        }
    }
}

/// The window of the copy that runs.
fn window() -> Option<HWND> {
    // winit's window class, with the app's title, so an Explorer window named "TMA Cloud" never matches.
    let title = HSTRING::from(crate::profile::name());
    // SAFETY: a static wide string and `title`, which outlives the call.
    unsafe { FindWindowW(w!("Window Class"), &title) }.ok()
}

fn focus_running() {
    let Some(hwnd) = window() else { return };
    // SAFETY: `hwnd` is a live top-level window found just above.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::channel;

    use super::*;

    #[test]
    fn a_second_start_waits_only_for_a_copy_that_is_closing() {
        let name = format!("Local\\TMACloudTest{}", std::process::id());
        // A thread stands in for the first copy: Windows abandons its mutex when it ends.
        let (held, is_held) = channel();
        let (end, ended) = channel::<()>();
        let first_name = name.clone();
        let first = std::thread::spawn(move || {
            let _ = held.send(take(&first_name, || false, || true).is_some());
            let _ = ended.recv();
        });
        assert_eq!(is_held.recv(), Ok(true));
        assert!(take(&name, || false, || true).is_none(), "it runs, so its window comes forward");
        let once = |asked: &AtomicBool| !asked.swap(true, Ordering::Relaxed);
        // The copy that closed is gone and another was quicker: its window comes forward.
        let asked = AtomicBool::new(false);
        let start = Instant::now();
        assert!(take(&name, || once(&asked), || true).is_none());
        assert!(start.elapsed() < LEAVING / 2, "and at once");

        // It has said it is done, and Windows is still ending it.
        let looked = Arc::new(AtomicBool::new(false));
        let seen = looked.clone();
        let second = std::thread::spawn(move || take(&name, || once(&seen), || false).is_some());
        std::thread::sleep(STEP * 6);
        assert!(looked.load(Ordering::Relaxed) && !second.is_finished(), "it still ends");
        drop(end);
        assert!(first.join().is_ok());
        assert!(matches!(second.join(), Ok(true)), "the second start opens the app");
    }
}
