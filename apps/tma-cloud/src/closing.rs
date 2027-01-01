//! The end of the app: the window goes at once, and what is left (the offline notice, Cloud
//! Drive's last saves) is finished without it. A copy started meanwhile waits for this one.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tma_client::Client;

use crate::drive::Drive;
use crate::presence::Presence;

/// How long closing the app waits for Cloud Drive to send its last saves and unmount.
const UNMOUNT_LIMIT: Duration = Duration::from_secs(15);
/// How long it waits for the server to take the offline notice.
const NOTICE_LIMIT: Duration = Duration::from_secs(2);
/// How long a new copy waits for one that is closing: a little more than that takes at most.
pub const WAIT_LIMIT: Duration = Duration::from_secs(20);

/// What is left to do once the window is gone.
#[derive(Default)]
struct Left {
    client: Option<Client>,
    /// Locked while the app closes, until `main` returns and drops it.
    marker: Option<File>,
}

/// What the app still runs when its window closes; every clone is the same one.
#[derive(Clone, Default)]
pub struct Closing {
    pub drive: Drive,
    pub presence: Presence,
    left: Arc<Mutex<Left>>,
}

impl Closing {
    fn left(&self) -> MutexGuard<'_, Left> {
        self.left.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window is closing: stop everything without waiting for it. `marker` tells a copy
    /// started from now on to wait (see `under_way`).
    pub fn begin(&self, client: Option<&Client>, marker: Option<PathBuf>) {
        self.drive.stop();
        self.presence.stop();
        let mut left = self.left();
        left.client = client.cloned();
        left.marker = marker.and_then(|path| mark(&path));
    }

    /// Wait for what `begin` stopped. The process would end under the drive while it still
    /// sends the last saves. Does nothing the second time.
    pub fn finish(&self) {
        let client = self.left().client.take();
        // Active Sessions shows this device offline now, not three minutes after its last heartbeat.
        if let Some(client) = client {
            self.presence.leave(&client, NOTICE_LIMIT);
        }
        if !self.drive.wait_unmounted(UNMOUNT_LIMIT) {
            log::warn!("Cloud Drive did not finish in {} seconds", UNMOUNT_LIMIT.as_secs());
        }
    }
}

/// The file a closing copy of this profile keeps locked.
pub fn marker() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join(crate::profile::name()).join("closing.lock"))
}

fn mark(path: &Path) -> Option<File> {
    let file = File::create(path).ok()?;
    // Shared, so two closing copies do not wait for each other; `under_way` holds it only for a moment.
    file.lock_shared().ok()?;
    Some(file)
}

/// Whether a copy of the app is closing: its window is gone, but its drive may still be there.
pub fn under_way(marker: &Path) -> bool {
    File::open(marker).is_ok_and(|file| matches!(file.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
}

/// Wait until no copy is closing any more. Windows has more to wait for (see `single`).
#[cfg_attr(windows, expect(dead_code, reason = "Windows waits in `single::claim`"))]
pub fn wait_for_others() {
    let Some(marker) = marker() else { return };
    let until = std::time::Instant::now() + WAIT_LIMIT;
    while under_way(&marker) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "tests fail loudly on purpose")]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    use super::*;

    /// A server that notes the path of every request once it has dealt with it, a heartbeat only
    /// `slow` after it came in; and how many came in.
    fn server(slow: Duration) -> (Client, Arc<Mutex<Vec<String>>>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let (seen, came) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicUsize::new(0)));
        let (log, count) = (seen.clone(), came.clone());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (log, count) = (log.clone(), count.clone());
                std::thread::spawn(move || {
                    let mut request = [0u8; 4096];
                    let read = stream.read(&mut request).unwrap_or(0);
                    count.fetch_add(1, Ordering::SeqCst);
                    let text = String::from_utf8_lossy(&request[..read]).into_owned();
                    let path = text.split(' ').nth(1).unwrap_or_default().to_string();
                    if !path.ends_with("/offline") {
                        std::thread::sleep(slow);
                    }
                    log.lock().unwrap().push(path);
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}");
                });
            }
        });
        (client, seen, came)
    }

    /// The app shows as offline while its drive still sends the last saves, also when it closes
    /// with a heartbeat on its way.
    #[test]
    fn no_heartbeat_follows_the_offline_notice() {
        let (client, seen, came) = server(Duration::from_millis(200));
        let closing = Closing::default();
        let mounted = closing.drive.mounted_for_test();
        let (heartbeat, beating) = (closing.presence.start(), client.clone());
        tma_client::rt::spawn(async move {
            heartbeat.run(&beating, "test", Duration::from_millis(1)).await;
        });
        while came.load(Ordering::SeqCst) < 3 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(seen.lock().unwrap().len(), 2, "the third heartbeat is still on its way");
        let unmounting = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(mounted);
        });
        closing.begin(Some(&client), None);
        closing.finish();
        unmounting.join().unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.last().map(String::as_str), Some("/api/sessions/offline"), "{seen:?}");
        assert_eq!(seen.iter().filter(|p| p.ends_with("/offline")).count(), 1);
    }

    #[test]
    fn a_closing_copy_is_seen_until_it_is_gone() {
        let marker = std::env::temp_dir().join(format!("tma-closing-{}.lock", std::process::id()));
        assert!(!under_way(&marker), "nothing ever closed here");
        let closing = Closing::default();
        closing.begin(None, Some(marker.clone()));
        let started = Instant::now();
        closing.finish();
        assert!(started.elapsed() < Duration::from_secs(1), "nothing to wait for");
        assert!(under_way(&marker), "until `main` returns");
        drop(closing);
        assert!(!under_way(&marker));
        let _ = std::fs::remove_file(marker);
    }
}
