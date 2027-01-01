//! A streaming ZIP writer: entries are written as they are read from the
//! bucket, sizes follow in data descriptors, ZIP64 records appear only when an
//! archive outgrows the classic limits, and already-compressed kinds are stored.

use std::collections::{HashMap, HashSet};
use std::io::Write;

use axum::http::{HeaderValue, header};
use axum::response::Response;
use bytes::{BufMut, Bytes, BytesMut};
use flate2::Compression;
use flate2::write::DeflateEncoder;
use futures::StreamExt;
use jiff::Timestamp;
use jiff::tz::Offset;
use tma_core::names::{numbered_name, portable_name};

use crate::crypto::Decryptor;
use crate::error::ApiError;
use crate::models::files::archive::{ArchiveEntry, CurrentFile, Selection};
use crate::state::AppState;
use crate::storage::ByteStreamBox;

const FLAGS: u16 = 0x0008 | 0x0800; // data descriptor + UTF-8 names
const U32_MAX: u64 = 0xFFFF_FFFF;

struct CdEntry {
    name: Vec<u8>,
    method: u16,
    time: u16,
    date: u16,
    crc: u32,
    compressed: u64,
    uncompressed: u64,
    offset: u64,
    is_dir: bool,
}

/// The byte layout of an archive; the caller streams entry data between headers.
#[derive(Default)]
pub struct ZipWriter {
    offset: u64,
    entries: Vec<CdEntry>,
}

fn dos_time(at: Timestamp) -> (u16, u16) {
    let at = Offset::UTC.to_datetime(at);
    let year = at.year().clamp(1980, 2107) as u16;
    let date = ((year - 1980) << 9) | ((at.month() as u16) << 5) | at.day() as u16;
    let time = ((at.hour() as u16) << 11) | ((at.minute() as u16) << 5) | (at.second() as u16 / 2);
    (time, date)
}

impl ZipWriter {
    /// The local header for an entry; `name` ends with "/" for a directory.
    pub fn begin(&mut self, name: &str, method: u16, modified: Timestamp) -> Bytes {
        let (time, date) = dos_time(modified);
        let name_bytes = name.as_bytes().to_vec();
        let mut b = BytesMut::with_capacity(30 + name_bytes.len());
        b.put_u32_le(0x0403_4b50);
        b.put_u16_le(45);
        b.put_u16_le(FLAGS);
        b.put_u16_le(method);
        b.put_u16_le(time);
        b.put_u16_le(date);
        b.put_u32_le(0);
        b.put_u32_le(0);
        b.put_u32_le(0);
        b.put_u16_le(name_bytes.len() as u16);
        b.put_u16_le(0);
        b.put_slice(&name_bytes);
        self.entries.push(CdEntry {
            name: name_bytes,
            method,
            time,
            date,
            crc: 0,
            compressed: 0,
            uncompressed: 0,
            offset: self.offset,
            is_dir: name.ends_with('/'),
        });
        self.offset += b.len() as u64;
        b.freeze()
    }

    /// Count bytes of entry data the caller wrote.
    pub fn wrote(&mut self, n: usize) {
        self.offset += n as u64;
    }

    /// The data descriptor closing the current entry.
    pub fn end(&mut self, crc: u32, compressed: u64, uncompressed: u64) -> Bytes {
        let zip64 = compressed > U32_MAX || uncompressed > U32_MAX;
        if let Some(e) = self.entries.last_mut() {
            e.crc = crc;
            e.compressed = compressed;
            e.uncompressed = uncompressed;
        }
        let mut b = BytesMut::with_capacity(24);
        b.put_u32_le(0x0807_4b50);
        b.put_u32_le(crc);
        if zip64 {
            b.put_u64_le(compressed);
            b.put_u64_le(uncompressed);
        } else {
            b.put_u32_le(compressed as u32);
            b.put_u32_le(uncompressed as u32);
        }
        self.offset += b.len() as u64;
        b.freeze()
    }

    /// The central directory and end records.
    pub fn finish(self) -> Bytes {
        let cd_start = self.offset;
        let mut b = BytesMut::new();
        for e in &self.entries {
            let mut extra = BytesMut::new();
            if e.uncompressed > U32_MAX || e.compressed > U32_MAX || e.offset > U32_MAX {
                let mut fields = BytesMut::new();
                if e.uncompressed > U32_MAX {
                    fields.put_u64_le(e.uncompressed);
                }
                if e.compressed > U32_MAX {
                    fields.put_u64_le(e.compressed);
                }
                if e.offset > U32_MAX {
                    fields.put_u64_le(e.offset);
                }
                extra.put_u16_le(0x0001);
                extra.put_u16_le(fields.len() as u16);
                extra.put_slice(&fields);
            }
            b.put_u32_le(0x0201_4b50);
            b.put_u16_le((3 << 8) | 45);
            b.put_u16_le(45);
            b.put_u16_le(FLAGS);
            b.put_u16_le(e.method);
            b.put_u16_le(e.time);
            b.put_u16_le(e.date);
            b.put_u32_le(e.crc);
            b.put_u32_le(e.compressed.min(U32_MAX) as u32);
            b.put_u32_le(e.uncompressed.min(U32_MAX) as u32);
            b.put_u16_le(e.name.len() as u16);
            b.put_u16_le(extra.len() as u16);
            b.put_u16_le(0);
            b.put_u16_le(0);
            b.put_u16_le(0);
            // Unix mode in the high half (0755 dir / 0644 file), MS-DOS directory bit in the low.
            let attrs: u32 = if e.is_dir { (0o40755 << 16) | 0x10 } else { 0o100644 << 16 };
            b.put_u32_le(attrs);
            b.put_u32_le(e.offset.min(U32_MAX) as u32);
            b.put_slice(&e.name);
            b.put_slice(&extra);
        }
        let cd_size = b.len() as u64;
        let count = self.entries.len() as u64;
        if count > 0xFFFF || cd_size > U32_MAX || cd_start > U32_MAX {
            let eocd64 = cd_start + cd_size;
            b.put_u32_le(0x0606_4b50);
            b.put_u64_le(44);
            b.put_u16_le(45);
            b.put_u16_le(45);
            b.put_u32_le(0);
            b.put_u32_le(0);
            b.put_u64_le(count);
            b.put_u64_le(count);
            b.put_u64_le(cd_size);
            b.put_u64_le(cd_start);
            b.put_u32_le(0x0706_4b50);
            b.put_u32_le(0);
            b.put_u64_le(eocd64);
            b.put_u32_le(1);
        }
        b.put_u32_le(0x0605_4b50);
        b.put_u16_le(0);
        b.put_u16_le(0);
        b.put_u16_le(count.min(0xFFFF) as u16);
        b.put_u16_le(count.min(0xFFFF) as u16);
        b.put_u32_le(cd_size.min(U32_MAX) as u32);
        b.put_u32_le(cd_start.min(U32_MAX) as u32);
        b.put_u16_le(0);
        b.freeze()
    }
}

/// An entry's name in the archive, with characters Windows cannot extract (":", "?")
/// replaced. A path too long for the format's 16-bit length goes under its id instead.
fn entry_name(path: &str, id: &str) -> String {
    let parts: Vec<String> = path.split('/').map(portable_name).collect();
    let name = parts.join("/");
    // A few less, for the "/" a folder's name ends with or the number in a repeated one.
    if name.len() < usize::from(u16::MAX) - 16 {
        return name;
    }
    format!("{id}/{}", parts.last().map(String::as_str).unwrap_or_default())
}

/// The names given out, in lower case as Windows and macOS compare them. Items picked from
/// several folders may share one, and extracting would keep only the last.
struct Names {
    given: HashSet<String>,
    /// Those of them a folder is still to take.
    awaited: HashSet<String>,
    /// The number to try next, by the first name with a number of that length: names that are
    /// cut to the same one go on where the last of them stopped.
    next: HashMap<String, u32>,
}

impl Names {
    /// Folders keep their names, as what is in them goes by those; files make way.
    fn with_folders<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let awaited: HashSet<_> = names.into_iter().map(|n| portable_name(n).to_lowercase()).collect();
        Self { given: awaited.clone(), awaited, next: HashMap::new() }
    }

    /// Take a folder's name; false when the archive has it already.
    fn folder(&mut self, name: &str) -> bool {
        let key = name.to_lowercase();
        self.awaited.remove(&key) || self.given.insert(key)
    }

    /// `name` for a file, numbered if it is taken.
    fn file(&mut self, name: String) -> String {
        if self.given.insert(name.to_lowercase()) {
            return name;
        }
        let (folder, leaf) = name.rfind('/').map_or(("", name.as_str()), |at| name.split_at(at + 1));
        let numbered = |n| format!("{folder}{}", numbered_name(leaf, n, true));
        for first in (0..9).map(|digits| 10u32.pow(digits)) {
            let next = self.next.entry(numbered(first).to_lowercase()).or_insert(first);
            while *next < first * 10 {
                let free = numbered(*next);
                *next += 1;
                if self.given.insert(free.to_lowercase()) {
                    return free;
                }
            }
        }
        name
    }
}

/// Open a listed file as it is now; `None` leaves it out, because it is gone by now. A save or
/// a deletion between reading the row and its object takes the object away: then look again.
async fn open(state: &AppState, items: &Selection, id: &str) -> anyhow::Result<Option<(CurrentFile, ByteStreamBox)>> {
    let mut missing: Option<String> = None;
    loop {
        let Some(file) = items.current(id).await? else { return Ok(None) };
        let Some(key) = file.path.clone().filter(|k| super::download::is_valid_key(k)) else { return Ok(None) };
        match state.storage.get(&key, None).await {
            Ok(source) => return Ok(Some((file, source))),
            Err(err) if missing.as_ref() == Some(&key) => return Err(err),
            Err(_) => missing = Some(key),
        }
    }
}

/// Stream a ZIP of `items`, calling `on_file` for each stored file added. `folders` are the
/// names of those picked together with files.
pub fn response<F>(
    state: &AppState,
    archive_name: &str,
    folders: &[&str],
    items: Selection,
    on_file: F,
) -> Result<Response, ApiError>
where
    F: Fn(&ArchiveEntry) + Send + 'static,
{
    let state = state.clone();
    let mut names = Names::with_folders(folders.iter().copied());
    let body = async_stream::try_stream! {
        let mut zip = ZipWriter::default();
        let mut entries = Box::pin(items.entries());
        while let Some(entry) = entries.next().await {
            let entry = entry?;
            let name = entry_name(&entry.archive_path, &entry.id);
            if entry.item_type == "folder" {
                if !names.folder(&name) {
                    continue;
                }
                yield zip.begin(&format!("{name}/"), 0, entry.modified);
                yield zip.end(0, 0, 0);
                continue;
            }
            // Before the header, which cannot be taken back.
            let Some((file, mut source)) = open(&state, &items, &entry.id).await? else { continue };
            on_file(&entry);
            let name = names.file(name);
            let kind = tma_core::file_kind(&entry.archive_path, file.mime_type.as_deref());
            let deflate = !kind.is_precompressed();
            let ikm = state.keyring.resolve_ikm(file.dek_wrapped.as_deref(), file.dek_kek_version)?;
            yield zip.begin(&name, if deflate { 8 } else { 0 }, file.modified);
            let mut decryptor = Some(Decryptor::new(ikm));
            let mut crc = crc32fast::Hasher::new();
            let mut encoder = deflate.then(|| DeflateEncoder::new(Vec::new(), Compression::fast()));
            let (mut raw, mut written) = (0u64, 0u64);
            loop {
                let next: Option<anyhow::Result<Bytes>> = source.next().await;
                let done = next.is_none();
                let plain: anyhow::Result<Vec<Bytes>> = match (next, decryptor.as_mut()) {
                    (Some(chunk), Some(d)) => chunk.and_then(|c| d.push(&c)),
                    (None, Some(_)) => decryptor.take().map(|d| d.finish().map(|last| vec![last])).unwrap_or_else(|| Ok(Vec::new())),
                    (_, None) => Err(anyhow::anyhow!("decryptor finished")),
                };
                let plain = plain?;
                for part in plain {
                    raw += part.len() as u64;
                    crc.update(&part);
                    let out = match encoder.as_mut() {
                        Some(enc) => {
                            enc.write_all(&part)?;
                            Bytes::from(std::mem::take(enc.get_mut()))
                        }
                        None => part,
                    };
                    if !out.is_empty() {
                        written += out.len() as u64;
                        zip.wrote(out.len());
                        yield out;
                    }
                }
                if done {
                    break;
                }
            }
            if let Some(enc) = encoder.take() {
                let tail = Bytes::from(enc.finish()?);
                written += tail.len() as u64;
                zip.wrote(tail.len());
                yield tail;
            }
            yield zip.end(crc.finalize(), written, raw);
        }
        yield zip.finish();
    };
    let mut builder = Response::builder().header(header::CONTENT_TYPE, "application/zip");
    if let Ok(value) =
        HeaderValue::from_str(&crate::util::content_disposition("attachment", &format!("{archive_name}.zip")))
    {
        builder = builder.header(header::CONTENT_DISPOSITION, value);
    }
    builder.body(super::download::stream_body(body)).map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_archive_is_valid() {
        let zip = ZipWriter::default().finish();
        assert_eq!(zip.len(), 22);
        assert_eq!(&zip[..4], &[0x50, 0x4b, 0x05, 0x06]);
    }

    #[test]
    fn a_path_too_long_for_the_format_is_shortened() {
        assert_eq!(entry_name("a/b?.txt", "id"), "a/b_.txt");
        let deep = format!("{}/leaf.txt", vec!["\u{1F600}".repeat(255); 100].join("/"));
        assert_eq!(entry_name(&deep, "id"), "id/leaf.txt");
    }

    /// Long names are cut to the same start, so thousands of them want the same numbers.
    #[test]
    fn many_repeated_long_names_are_numbered_quickly() {
        let mut names = Names::with_folders([]);
        let started = std::time::Instant::now();
        let all = (0..2).flat_map(|_| 0..10_000).map(|i| names.file(format!("{}{i:04}.txt", "x".repeat(247))));
        assert_eq!(all.collect::<std::collections::HashSet<_>>().len(), 20_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[test]
    fn single_stored_entry_layout() {
        let mut zip = ZipWriter::default();
        let header = zip.begin("a.txt", 0, Timestamp::now());
        assert_eq!(header.len(), 30 + 5);
        zip.wrote(3);
        let descriptor = zip.end(crc32fast::hash(b"abc"), 3, 3);
        assert_eq!(descriptor.len(), 16);
        let tail = zip.finish();
        assert!(tail.len() > 22);
    }
}
