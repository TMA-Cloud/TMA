//! Taking what was picked in the browser, and why a file could not be read.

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
pub(super) use files::browser_folder;

#[cfg(target_arch = "wasm32")]
mod files {
    use tma_client::{Source, UploadFile};

    use crate::platform::Picked;

    impl Picked {
        /// Take a file by its handle, its contents still on disk; one the browser cannot
        /// read is left out here, with the reason, rather than failing once it is sent.
        pub(in crate::platform) async fn take(
            &mut self,
            file: &web_sys::File,
            dir: Option<String>,
            modified_ms: Option<i64>,
        ) {
            let readable = tma_client::check_readable(file).await;
            let contents = readable.map(|()| (file.size() as u64, Source::Blob(file.clone().into())));
            self.add(file.name(), dir, modified_ms, contents);
        }

        /// Take a file's size and contents, or note why it could not be read.
        pub(in crate::platform) fn add(
            &mut self,
            name: String,
            dir: Option<String>,
            modified_ms: Option<i64>,
            contents: Result<(u64, Source), String>,
        ) {
            match contents {
                Ok((size, source)) => {
                    self.files.push(UploadFile { name, size, source, modified_ms, relative_dir: dir });
                }
                Err(err) => {
                    let shown = dir.map_or_else(|| name.clone(), |dir| format!("{dir}/{name}"));
                    self.left_out.push((shown, format!("The file could not be read: {err}")));
                }
            }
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
            out.take(&file, relative_dir, Some(file.last_modified() as i64)).await;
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
