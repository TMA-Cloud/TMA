//! What differs between the browser and the desktop: picking files, saving
//! downloads, dropped files and opening links.

use tma_client::{Source, UploadFile};

/// Files one upload takes, and how many levels of subfolders.
#[cfg(not(target_arch = "wasm32"))]
const MAX_FILES: usize = 50_000;
#[cfg(not(target_arch = "wasm32"))]
const MAX_DEPTH: usize = 64;

/// What a pick, drop or paste brought.
#[derive(Default)]
pub struct Picked {
    pub files: Vec<UploadFile>,
    /// Items found but not taken, as (path, reason).
    pub left_out: Vec<(String, String)>,
}

impl From<Vec<UploadFile>> for Picked {
    fn from(files: Vec<UploadFile>) -> Self {
        Self { files, left_out: Vec::new() }
    }
}

/// Files chosen in the system picker.
pub async fn pick_files() -> Picked {
    let Some(handles) = rfd::AsyncFileDialog::new().set_title("Upload files").pick_files().await else {
        return Picked::default();
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let paths: Vec<_> = handles.iter().map(|h| h.path().to_path_buf()).collect();
        uploads_from_paths(&paths)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut out = Vec::with_capacity(handles.len());
        for handle in handles {
            let name = handle.file_name();
            let bytes = handle.read().await;
            out.push(UploadFile {
                name,
                size: bytes.len() as u64,
                source: Source::Bytes(bytes.into()),
                modified_ms: None,
                relative_dir: None,
            });
        }
        out.into()
    }
}

/// A whole folder, keeping its structure.
pub async fn pick_folder() -> Picked {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let Some(handle) = rfd::AsyncFileDialog::new().set_title("Upload a folder").pick_folder().await else {
            return Picked::default();
        };
        uploads_from_paths(&[handle.path().to_path_buf()])
    }
    #[cfg(target_arch = "wasm32")]
    browser_folder().await.into()
}

/// A folder input (`webkitdirectory`), as the web app used: each file comes with its
/// path inside the folder. A cancelled picker resolves empty.
#[cfg(target_arch = "wasm32")]
async fn browser_folder() -> Vec<UploadFile> {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return Vec::new() };
    let Ok(input) = document.create_element("input").map(|e| e.unchecked_into::<web_sys::HtmlInputElement>()) else {
        return Vec::new();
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
    let Some(files) = input.files() else { return Vec::new() };
    let mut out = Vec::new();
    for index in 0..files.length() {
        let Some(file) = files.get(index) else { continue };
        let path = js_sys::Reflect::get(&file, &"webkitRelativePath".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_else(|| file.name());
        let Ok(buffer) = wasm_bindgen_futures::JsFuture::from(file.array_buffer()).await else { continue };
        let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
        let relative_dir = path.rsplit_once('/').map(|(dir, _)| dir.to_string()).filter(|d| !d.is_empty());
        out.push(UploadFile {
            name: file.name(),
            size: bytes.len() as u64,
            source: Source::Bytes(bytes.into()),
            modified_ms: Some(file.last_modified() as i64),
            relative_dir,
        });
    }
    out
}

/// Reads chosen folders without following links, noting everything it leaves out.
#[cfg(not(target_arch = "wasm32"))]
struct Walk {
    picked: Picked,
    max_files: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl Walk {
    fn leave_out(&mut self, name: String, reason: impl Into<String>) {
        self.picked.left_out.push((name, reason.into()));
    }

    fn file(&mut self, path: &std::path::Path, relative_dir: Option<String>) {
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
        let shown = relative_dir.as_ref().map_or_else(|| name.to_string(), |dir| format!("{dir}/{name}"));
        if self.picked.files.len() >= self.max_files {
            return self.leave_out(shown, over_limit(self.max_files));
        }
        match from_path(path, relative_dir) {
            Ok(file) => self.picked.files.push(file),
            Err(err) => self.leave_out(shown, format!("The file could not be read: {err}")),
        }
    }

    fn folder(&mut self, dir: &std::path::Path, relative: &str) {
        // Very deep or huge trees are capped so a stray pick cannot exhaust memory.
        if self.picked.files.len() >= self.max_files {
            return self.leave_out(format!("{relative} (whole folder)"), over_limit(self.max_files));
        }
        if relative.matches('/').count() > MAX_DEPTH {
            let reason = format!("Folders more than {MAX_DEPTH} levels deep are not uploaded");
            return self.leave_out(format!("{relative} (whole folder)"), reason);
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => return self.leave_out(relative.to_string(), format!("The folder could not be opened: {err}")),
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    self.leave_out(relative.to_string(), format!("The folder could not be read to the end: {err}"));
                    continue;
                }
            };
            let shown = format!("{relative}/{}", entry.file_name().to_string_lossy());
            match entry.file_type() {
                Ok(kind) if kind.is_symlink() => self.leave_out(shown, "Links are not followed"),
                Ok(kind) if kind.is_dir() => self.folder(&entry.path(), &shown),
                Ok(kind) if kind.is_file() => self.file(&entry.path(), Some(relative.to_string())),
                Ok(_) => self.leave_out(shown, "Not a regular file"),
                Err(err) => self.leave_out(shown, format!("The file could not be read: {err}")),
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn over_limit(max_files: usize) -> String {
    format!("One upload takes up to {max_files} files")
}

#[cfg(not(target_arch = "wasm32"))]
fn from_path(path: &std::path::Path, relative_dir: Option<String>) -> std::io::Result<UploadFile> {
    let meta = std::fs::metadata(path)?;
    let name = path.file_name().ok_or(std::io::ErrorKind::InvalidFilename)?.to_string_lossy().to_string();
    let modified_ms =
        meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
    Ok(UploadFile { name, size: meta.len(), source: Source::Path(path.to_path_buf()), modified_ms, relative_dir })
}

/// Local files and folders to upload; folders keep their structure (desktop only).
#[cfg(not(target_arch = "wasm32"))]
pub fn uploads_from_paths(paths: &[std::path::PathBuf]) -> Picked {
    collect(paths, MAX_FILES)
}

#[cfg(not(target_arch = "wasm32"))]
fn collect(paths: &[std::path::PathBuf], max_files: usize) -> Picked {
    let mut walk = Walk { picked: Picked::default(), max_files };
    for path in paths {
        if path.is_dir() {
            let top = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            walk.folder(path, &top);
        } else {
            walk.file(path, None);
        }
    }
    walk.picked
}

/// Files dropped on the window: paths on desktop (folders keep their structure), read bytes on the web.
pub async fn dropped(files: Vec<egui::DroppedFileHandle>) -> Picked {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let paths: Vec<_> = files.iter().map(|f| f.path().to_path_buf()).collect();
        uploads_from_paths(&paths)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut out = Vec::new();
        for file in files {
            let name = file
                .path()
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Untitled".into());
            match file.bytes_async().await {
                Ok(bytes) => out.push(UploadFile {
                    name,
                    size: bytes.len() as u64,
                    source: Source::Bytes(bytes.into()),
                    modified_ms: None,
                    relative_dir: None,
                }),
                Err(err) => log::warn!("Cannot read dropped file {name}: {err}"),
            }
        }
        out.into()
    }
}

/// Where to save a download (desktop).
#[cfg(not(target_arch = "wasm32"))]
pub async fn save_path(suggested: String) -> Option<std::path::PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title("Save")
        .set_file_name(&suggested)
        .save_file()
        .await
        .map(|h| h.path().to_path_buf())
}

/// Save text as a file the user keeps; false when they cancelled.
#[cfg(not(target_arch = "wasm32"))]
pub async fn save_text(name: String, content: String) -> Result<bool, String> {
    let Some(path) = save_path(name).await else { return Ok(false) };
    std::fs::write(&path, content).map(|_| true).map_err(|e| e.to_string())
}

/// Save text as a file the user keeps: the browser downloads it.
#[cfg(target_arch = "wasm32")]
pub async fn save_text(name: String, content: String) -> Result<bool, String> {
    let parts = js_sys::Array::of1(&wasm_bindgen::JsValue::from_str(&content));
    let blob = web_sys::Blob::new_with_str_sequence(&parts).map_err(|_| "Cannot build the file".to_string())?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|_| "Cannot build the file".to_string())?;
    // Not revoked: some browsers read the URL after the click returns.
    browser_download(&url, &name);
    Ok(true)
}

/// Show TMA Cloud's own pointers over the page, from the light or dark set.
#[cfg(target_arch = "wasm32")]
pub fn use_app_cursors(dark: bool) {
    const STYLE: &str = "tma-cursors";
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    if let Some(root) = document.document_element() {
        let _ = root.set_attribute("data-theme", if dark { "dark" } else { "light" });
    }
    if document.get_element_by_id(STYLE).is_none()
        && let (Ok(style), Some(head)) = (document.create_element("style"), document.head())
    {
        style.set_id(STYLE);
        style.set_text_content(Some(&crate::cursors::css()));
        let _ = head.append_child(&style);
    }
}

/// Natively the desktop host swaps the cursor itself.
#[cfg(not(target_arch = "wasm32"))]
pub fn use_app_cursors(_dark: bool) {}

/// Let the browser download a URL (the session cookie authorizes it).
#[cfg(target_arch = "wasm32")]
pub fn browser_download(url: &str, name: &str) {
    use wasm_bindgen::JsCast;
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Ok(element) = document.create_element("a") else { return };
    let Ok(anchor) = element.dyn_into::<web_sys::HtmlAnchorElement>() else { return };
    anchor.set_href(url);
    anchor.set_download(name);
    anchor.click();
}

/// Post a download ticket from a hidden form, so the browser streams the response to disk.
/// The form targets a hidden frame: an error page lands there instead of replacing the app.
#[cfg(target_arch = "wasm32")]
pub fn browser_post_download(url: &str, ticket: &str) {
    use wasm_bindgen::JsCast;
    const FRAME: &str = "tma-download-frame";
    let Some(document) = web_sys::window().and_then(|w| w.document()) else { return };
    let Some(body) = document.body() else { return };
    if document.get_element_by_id(FRAME).is_none() {
        let Ok(frame) = document.create_element("iframe") else { return };
        let _ = frame.set_attribute("id", FRAME);
        let _ = frame.set_attribute("name", FRAME);
        let _ = frame.set_attribute("hidden", "");
        let _ = body.append_child(&frame);
    }
    let (Ok(form), Ok(input)) = (document.create_element("form"), document.create_element("input")) else { return };
    let _ = form.set_attribute("method", "post");
    let _ = form.set_attribute("action", url);
    let _ = form.set_attribute("target", FRAME);
    let _ = input.set_attribute("type", "hidden");
    let _ = input.set_attribute("name", "ticket");
    let _ = input.set_attribute("value", ticket);
    let _ = form.append_child(&input);
    let _ = body.append_child(&form);
    if let Ok(form) = form.dyn_into::<web_sys::HtmlFormElement>() {
        let _ = form.submit();
        form.remove();
    }
}

/// Open a link in a new browser tab (web) or the default browser (desktop host).
pub fn open_url(url: &str) {
    #[cfg(target_arch = "wasm32")]
    if let Some(window) = web_sys::window() {
        let _ = window.open_with_url_and_target(url, "_blank");
    }
    #[cfg(not(target_arch = "wasm32"))]
    log::info!("open {url}");
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::io::Result;
    use std::path::{Path, PathBuf};

    /// A real folder, removed with everything in it when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str, files: &[&str]) -> Result<Self> {
            let root = std::env::temp_dir().join(format!("tma-ui-walk-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let folder = Self(root);
            for file in files {
                let path = folder.0.join(file);
                std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
                std::fs::write(path, "x")?;
            }
            Ok(folder)
        }

        fn top(&self) -> PathBuf {
            self.0.join("Top")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A junction on Windows, where symbolic links need extra rights.
    fn link_folder(link: &Path, target: &Path) -> Result<()> {
        #[cfg(windows)]
        {
            let done = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output()?;
            assert!(done.status.success());
            Ok(())
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link)
    }

    fn taken(picked: &Picked) -> Vec<String> {
        let mut paths: Vec<String> =
            picked.files.iter().map(|f| format!("{}/{}", f.relative_dir.as_deref().unwrap_or(""), f.name)).collect();
        paths.sort();
        paths
    }

    #[test]
    fn a_link_is_left_out_with_its_reason() -> Result<()> {
        let folder = Folder::new("link", &["Top/a.txt", "Top/Sub/b.txt"])?;
        link_folder(&folder.top().join("Sub").join("Back"), &folder.top())?;
        let picked = uploads_from_paths(&[folder.top()]);
        assert_eq!(taken(&picked), ["Top/Sub/b.txt", "Top/a.txt"]);
        assert_eq!(picked.left_out, [("Top/Sub/Back".to_string(), "Links are not followed".to_string())]);
        Ok(())
    }

    #[test]
    fn everything_past_the_file_limit_is_named() -> Result<()> {
        let folder = Folder::new("limit", &["Top/a.txt", "Top/b.txt", "Top/c.txt", "Next/d.txt", "Next/e.txt"])?;
        let picked = collect(&[folder.top(), folder.0.join("Next"), folder.top().join("a.txt")], 2);
        assert_eq!(picked.files.len(), 2);
        let mut found = taken(&picked);
        for (name, reason) in picked.left_out {
            assert_eq!(reason, "One upload takes up to 2 files");
            found.push(name);
        }
        found.sort();
        assert_eq!(found, ["Next (whole folder)", "Top/a.txt", "Top/b.txt", "Top/c.txt", "a.txt"]);
        Ok(())
    }

    #[test]
    fn a_folder_too_deep_is_named_and_the_level_above_it_is_taken() -> Result<()> {
        let level = |n: usize| format!("Top{}", "/d".repeat(n));
        let (last, past) = (format!("{}/in.txt", level(64)), format!("{}/out.txt", level(65)));
        let folder = Folder::new("deep", &[&last, &past])?;
        let picked = uploads_from_paths(&[folder.top()]);
        assert_eq!(taken(&picked), [last]);
        let reason = "Folders more than 64 levels deep are not uploaded".to_string();
        assert_eq!(picked.left_out, [(format!("{} (whole folder)", level(65)), reason)]);
        Ok(())
    }

    #[test]
    fn what_cannot_be_read_is_left_out_with_the_reason() -> Result<()> {
        let folder = Folder::new("unreadable", &["Top/a.txt"])?;
        let mut walk = Walk { picked: Picked::default(), max_files: MAX_FILES };
        // Gone since it was listed: a refusal takes the same path, without needing another account.
        walk.folder(&folder.top().join("Gone"), "Top/Gone");
        walk.file(&folder.top().join("gone.txt"), Some("Top".into()));
        walk.folder(&folder.top(), "Top");
        assert_eq!(taken(&walk.picked), ["Top/a.txt"]);
        let left_out = &walk.picked.left_out;
        assert_eq!(left_out.len(), 2, "{left_out:?}");
        let ((dir, why_dir), (file, why_file)) = (&left_out[0], &left_out[1]);
        assert_eq!((dir.as_str(), file.as_str()), ("Top/Gone", "Top/gone.txt"));
        assert!(why_dir.starts_with("The folder could not be opened: "), "{why_dir}");
        assert!(why_file.starts_with("The file could not be read: "), "{why_file}");
        Ok(())
    }
}
