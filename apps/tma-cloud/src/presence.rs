//! This device in Active Sessions: a heartbeat every minute while someone is signed in.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tma_client::Client;

pub const EVERY: Duration = Duration::from_secs(60);

/// One sign-in's heartbeat.
#[derive(Default)]
pub struct Heartbeat {
    /// Set at sign-out; other work of the same sign-in ends with it too.
    pub stop: Arc<AtomicBool>,
    sending: AtomicBool,
}

impl Heartbeat {
    /// Send until stopped or refused; true when the session ended elsewhere.
    pub async fn run(&self, client: &Client, client_id: &str, every: Duration) -> bool {
        loop {
            self.sending.store(true, Ordering::SeqCst);
            // Asked after `sending` is set, so `leave` never misses one about to go out.
            if self.stop.load(Ordering::SeqCst) {
                self.sending.store(false, Ordering::SeqCst);
                return false;
            }
            let sent = client.client_heartbeat(env!("CARGO_PKG_VERSION"), platform(), client_id).await;
            self.sending.store(false, Ordering::SeqCst);
            if sent.is_err_and(|err| err.is_unauthorized()) {
                return !self.stop.load(Ordering::SeqCst);
            }
            tma_client::rt::sleep(every).await;
        }
    }
}

/// The latest sign-in's heartbeat, if any; every clone is the same one.
#[derive(Clone, Default)]
pub struct Presence(Arc<Mutex<Option<Arc<Heartbeat>>>>);

impl Presence {
    fn latest(&self) -> MutexGuard<'_, Option<Arc<Heartbeat>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn start(&self) -> Arc<Heartbeat> {
        self.stop();
        let heartbeat = Arc::new(Heartbeat::default());
        *self.latest() = Some(heartbeat.clone());
        heartbeat
    }

    pub fn stop(&self) {
        if let Some(heartbeat) = self.latest().as_ref() {
            heartbeat.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stop, tell the server this device is offline, and be done within `limit`. A heartbeat
    /// already on its way is waited for: landing after the notice, it would undo it.
    pub fn leave(&self, client: &Client, limit: Duration) {
        let until = Instant::now() + limit;
        self.stop();
        let latest = self.latest().clone();
        while latest.as_ref().is_some_and(|l| l.sending.load(Ordering::SeqCst)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        client.session_offline_before_exit(until.saturating_duration_since(Instant::now()));
    }
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}
