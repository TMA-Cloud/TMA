//! One app at a time on Windows: a second launch brings the running window
//! forward and exits, so two copies never fight over Cloud Drive.
#![expect(unsafe_code, reason = "a named mutex and window calls through Win32")]

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};
use windows::core::{HSTRING, w};

/// Held for the life of the process; Windows frees it when the process ends.
pub struct Guard(#[expect(dead_code, reason = "held only so Windows keeps the mutex until the process ends")] HANDLE);

/// `None` when another copy is running (its window has been brought forward).
/// If the check itself fails, this copy runs.
pub fn claim() -> Option<Guard> {
    // The demo profile has its own mutex, so it runs beside a real copy.
    let name =
        HSTRING::from(if crate::profile::is_demo() { "Local\\TMACloudDesktopDemo" } else { "Local\\TMACloudDesktop" });
    // SAFETY: a named mutex with default security; `name` outlives the call.
    let Ok(mutex) = (unsafe { CreateMutexW(None, true, &name) }) else {
        return Some(Guard(HANDLE::default()));
    };
    // SAFETY: reads this thread's last error, set by the call just above.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        focus_running();
        return None;
    }
    Some(Guard(mutex))
}

fn focus_running() {
    // winit's window class, with the app's title, so an Explorer window named "TMA Cloud" never matches.
    let title = HSTRING::from(crate::profile::name());
    // SAFETY: a static wide string and `title`, which outlives the call.
    let Ok(hwnd) = (unsafe { FindWindowW(w!("Window Class"), &title) }) else { return };
    // SAFETY: `hwnd` is a live top-level window found just above.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}
