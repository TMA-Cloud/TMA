//! Sending an upload's form from the browser. An XMLHttpRequest instead of reqwest:
//! it takes the picked file without reading it into the page's memory, tells how much
//! is sent, and can be stopped.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, FormData, ProgressEvent, XmlHttpRequest};

use crate::error::{ApiError, ApiResult};
use crate::http::{Client, answered, device_id};
use crate::transfer::{CANCEL_CHECK, Form, Progress, Source, UploadFile, mime_for};

fn reason(err: &JsValue) -> String {
    let message = js_sys::Reflect::get(err, &"message".into()).ok().and_then(|m| m.as_string());
    message.filter(|m| !m.is_empty()).unwrap_or_else(|| "the browser gave no reason".into())
}

/// Whether the browser can read a picked or dropped file, or its reason for refusing: a file
/// moved or deleted since it was picked, or a folder. Sending one only fails like a lost
/// connection, so it is asked for one byte first. An empty file has none, so all of it is read.
pub async fn check_readable(file: &Blob) -> Result<(), String> {
    let start = if file.size() > 1.0 { file.slice_with_i32_and_i32(0, 1) } else { Ok(file.clone()) };
    let start = start.map_err(|e| reason(&e))?;
    JsFuture::from(start.array_buffer()).await.map(drop).map_err(|e| reason(&e))
}

/// What to send, typed by its name as on the desktop. Slicing a file reads nothing.
fn blob(file: &UploadFile) -> Result<Blob, JsValue> {
    let mime = mime_for(&file.name);
    match &file.source {
        Source::Blob(blob) => blob.slice_with_f64_and_f64_and_content_type(0.0, blob.size(), &mime),
        Source::Bytes(bytes) => {
            let options = BlobPropertyBag::new();
            options.set_type(&mime);
            let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_ref()));
            Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        }
    }
}

/// Send `form` and wait until the request has ended, however it did.
async fn sent(url: &str, form: &Form<'_>, progress: &Arc<Progress>) -> Result<XmlHttpRequest, JsValue> {
    let data = FormData::new()?;
    for (name, value) in &form.texts {
        data.append_with_str(name, value)?;
    }
    data.append_with_blob_and_filename(form.part, &blob(form.file)?, &form.file.name)?;

    let request = XmlHttpRequest::new()?;
    request.open_with_async("POST", url, true)?;
    request.set_with_credentials(true);
    request.set_request_header("x-requested-with", "XMLHttpRequest")?;
    if let Some(id) = device_id() {
        request.set_request_header(tma_core::DEVICE_HEADER_NAME, id)?;
    }
    let (counted, size) = (progress.clone(), form.file.size);
    let moved = Closure::<dyn FnMut(ProgressEvent)>::new(move |event: ProgressEvent| {
        // The form around the file counts as well, so this can pass the file's own size.
        counted.done.store((event.loaded() as u64).min(size), Ordering::Relaxed);
    });
    request.upload()?.set_onprogress(Some(moved.as_ref().unchecked_ref()));
    let ended = js_sys::Promise::new(&mut |resolve, _| request.set_onloadend(Some(&resolve)));
    request.send_with_opt_form_data(Some(&data))?;

    let (watched, progress) = (request.clone(), progress.clone());
    wasm_bindgen_futures::spawn_local(async move {
        while watched.ready_state() != XmlHttpRequest::DONE {
            if progress.is_cancelled() {
                let _ = watched.abort();
                return;
            }
            crate::rt::sleep(CANCEL_CHECK).await;
        }
    });
    JsFuture::from(ended).await?;
    Ok(request)
}

impl Client {
    pub(crate) async fn send_form<T: DeserializeOwned>(
        &self,
        path: &str,
        form: Form<'_>,
        progress: Arc<Progress>,
    ) -> ApiResult<T> {
        if progress.is_cancelled() {
            return Err(ApiError::cancelled());
        }
        let cannot_send = |e: JsValue| ApiError::local(format!("Cannot send {}: {}", form.file.name, reason(&e)));
        let request = sent(&self.url(path), &form, &progress).await.map_err(cannot_send)?;
        // 0 until there was an answer.
        if let Some(status) = request.status().ok().filter(|s| *s != 0).and_then(|s| StatusCode::from_u16(s).ok()) {
            return answered(status, &request.response_text().ok().flatten().unwrap_or_default());
        }
        if progress.is_cancelled() {
            return Err(ApiError::cancelled());
        }
        // The browser does not say why: the file may have gone since it was picked.
        if let Source::Blob(file) = &form.file.source
            && let Err(why) = check_readable(file).await
        {
            return Err(ApiError::local(format!("Cannot read {}: {why}", form.file.name)));
        }
        Err(ApiError::local("Cannot reach the server: the upload was cut off"))
    }
}
