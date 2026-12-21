//! Reading what was picked in the browser, and why a file could not be read.

/// eframe hands over a drop's error as `JsValue(NotFoundError: reason\nstack)`; people get the reason.
pub(super) fn browser_reason(err: &str) -> &str {
    let inner = err.strip_prefix("JsValue(").map_or(err, |e| e.strip_suffix(')').unwrap_or(e));
    let line = inner.lines().next().unwrap_or(inner);
    match line.split_once("Error: ") {
        Some((kind, reason)) if !kind.contains(' ') => reason,
        _ => line,
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) use files::{browser_folder, read_in_browser};

#[cfg(target_arch = "wasm32")]
mod files {
    use tma_client::{Source, UploadFile};

    use crate::platform::Picked;

    impl Picked {
        /// Take a file the browser read, or note why it could not.
        pub(in crate::platform) fn read(
            &mut self,
            name: String,
            dir: Option<String>,
            modified_ms: Option<i64>,
            bytes: Result<Vec<u8>, String>,
        ) {
            match bytes {
                Ok(bytes) => self.files.push(UploadFile {
                    name,
                    size: bytes.len() as u64,
                    source: Source::Bytes(bytes.into()),
                    modified_ms,
                    relative_dir: dir,
                }),
                Err(err) => {
                    let shown = dir.map_or_else(|| name.clone(), |dir| format!("{dir}/{name}"));
                    self.left_out.push((shown, format!("The file could not be read: {err}")));
                }
            }
        }
    }

    /// The whole file, or the browser's reason for refusing.
    pub(in crate::platform) async fn read_in_browser(file: &web_sys::File) -> Result<Vec<u8>, String> {
        match wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await {
            Ok(buffer) => Ok(js_sys::Uint8Array::new(&buffer).to_vec()),
            Err(err) => Err(js_sys::Reflect::get(&err, &"message".into())
                .ok()
                .and_then(|m| m.as_string())
                .unwrap_or_else(|| "the browser gave no reason".into())),
        }
    }

    /// A folder input (`webkitdirectory`), as the web app used: each file comes with its
    /// path inside the folder. A cancelled picker resolves empty.
    pub(in crate::platform) async fn browser_folder() -> Picked {
        use wasm_bindgen::JsCast;
        use wasm_bindgen::closure::Closure;
        let Some(document) = web_sys::window().and_then(|w| w.document()) else { return Picked::default() };
        let Ok(input) = document.create_element("input").map(|e| e.unchecked_into::<web_sys::HtmlInputElement>())
        else {
            return Picked::default();
        };
        input.set_type("file");
        let _ = input.set_attribute("webkitdirectory", "");
        let _ = input.set_attribute("multiple", "");
        let picked = js_sys::Promise::new(&mut |resolve, _| {
            let done = Closure::<dyn FnMut()>::once_into_js(move || {
                let _ = resolve.call0(&wasm_bindgen::JsValue::NULL);
            });
            let target: &web_sys::EventTarget = input.as_ref();
            let _ = target.add_event_listener_with_callback("change", done.unchecked_ref());
            let _ = target.add_event_listener_with_callback("cancel", done.unchecked_ref());
        });
        input.click();
        let _ = wasm_bindgen_futures::JsFuture::from(picked).await;
        let Some(files) = input.files() else { return Picked::default() };
        let mut out = Picked::default();
        for index in 0..files.length() {
            let Some(file) = files.get(index) else { continue };
            let path = js_sys::Reflect::get(&file, &"webkitRelativePath".into())
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_else(|| file.name());
            let relative_dir = path.rsplit_once('/').map(|(dir, _)| dir.to_string()).filter(|d| !d.is_empty());
            out.read(file.name(), relative_dir, Some(file.last_modified() as i64), read_in_browser(&file).await);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::browser_reason;

    #[test]
    fn a_browser_error_reads_as_its_reason() {
        for raw in
            ["JsValue(NotFoundError: It is gone.\nundefined)", "JsValue(NotFoundError: It is gone.)", "It is gone."]
        {
            assert_eq!(browser_reason(raw), "It is gone.");
        }
    }
}
