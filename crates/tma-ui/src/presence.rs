//! Browser presence around the page's life: a closing page tells the server it went offline, and
//! a page brought back from the back/forward cache reports in at once, so Active Sessions shows a
//! tab's real state instead of waiting out the three-minute heartbeat window.

use tma_client::Client;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::closure::Closure;

#[cfg(target_arch = "wasm32")]
type Listener = Closure<dyn FnMut(web_sys::Event)>;

/// Listening to the page while signed in; dropping it stops.
pub struct PageWatch {
    #[cfg(target_arch = "wasm32")]
    listeners: Vec<(&'static str, Listener)>,
}

#[cfg(target_arch = "wasm32")]
impl PageWatch {
    pub fn start(client: &Client) -> Self {
        use wasm_bindgen::JsCast;

        let leaving = client.clone();
        let hide = Listener::new(move |_| leaving.session_offline_on_unload());
        let back = client.clone();
        let show = Listener::new(move |event: web_sys::Event| {
            // The first load already reported in; only a page restored from the cache has to.
            if event.dyn_ref::<web_sys::PageTransitionEvent>().is_some_and(|e| e.persisted()) {
                let client = back.clone();
                tma_client::rt::spawn(async move {
                    if let Err(err) = client.session_heartbeat().await {
                        log::debug!("Session heartbeat failed: {err}");
                    }
                });
            }
        });
        let listeners = vec![("pagehide", hide), ("pageshow", show)];
        if let Some(window) = web_sys::window() {
            for (name, listener) in &listeners {
                let _ = window.add_event_listener_with_callback(name, listener.as_ref().unchecked_ref());
            }
        }
        Self { listeners }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for PageWatch {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;

        if let Some(window) = web_sys::window() {
            for (name, listener) in &self.listeners {
                let _ = window.remove_event_listener_with_callback(name, listener.as_ref().unchecked_ref());
            }
        }
    }
}

/// The desktop app says it is closing itself (see `on_exit` in the app).
#[cfg(not(target_arch = "wasm32"))]
impl PageWatch {
    pub fn start(_client: &Client) -> Self {
        Self {}
    }
}
