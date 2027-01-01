//! A placeholder's state, read straight from cldapi without opening it for data, so
//! nothing downloads and no app holding the file is in the way.
#![expect(unsafe_code, reason = "reads placeholder state through the cldapi C API")]

use std::ffi::OsString;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT, ERROR_INVALID_FUNCTION, ERROR_NOT_A_CLOUD_FILE, HANDLE,
};
use windows::Win32::Storage::CloudFilters::{
    CF_IN_SYNC_STATE_IN_SYNC, CF_PIN_STATE, CF_PIN_STATE_PINNED, CF_PIN_STATE_UNPINNED, CF_PLACEHOLDER_INFO_STANDARD,
    CF_PLACEHOLDER_STANDARD_INFO, CF_PLACEHOLDER_STATE_PARTIAL, CF_SET_IN_SYNC_FLAG_NONE, CF_SYNC_ROOT_BASIC_INFO,
    CF_SYNC_ROOT_INFO_BASIC, CfGetPlaceholderInfo, CfGetPlaceholderStateFromAttributeTag, CfGetSyncRootInfoByPath,
    CfSetInSyncState,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FileAttributeTagInfo, GetFileInformationByHandleEx,
    GetLongPathNameW, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::core::HSTRING;

/// The largest identity Windows stores with a placeholder.
const MAX_IDENTITY: usize = 4096;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const WRITE_DAC: u32 = 0x0004_0000;
/// Lets a folder be opened as a file handle.
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

pub struct State {
    pub identity: Vec<u8>,
    pub in_sync: bool,
    /// A folder whose contents have not been listed yet (or a file not downloaded).
    pub partial: bool,
    /// Bytes of a file's contents written here since it was last in sync.
    pub changed: i64,
    pub pin: Pin,
}

/// What Explorer was asked to do with a file or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pin {
    Unset,
    /// "Always keep on this device".
    Keep,
    /// "Free up space".
    Free,
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn read_i64(bytes: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_ne_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

pub(super) fn open(path: &Path) -> std::io::Result<std::fs::File> {
    // Attributes only, shared with everyone: never downloads the file or gets in an app's way.
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

fn partial(file: &std::fs::File) -> std::io::Result<bool> {
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `tag` is a writable FILE_ATTRIBUTE_TAG_INFO of the size passed, and
    // the handle is open for as long as `file` lives.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileAttributeTagInfo,
            (&mut tag as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .map_err(std::io::Error::other)?;
    // SAFETY: a pure function of the two values passed.
    let state = unsafe { CfGetPlaceholderStateFromAttributeTag(tag.FileAttributes, tag.ReparseTag) };
    Ok(state.0 & CF_PLACEHOLDER_STATE_PARTIAL.0 != 0)
}

/// Whether Windows still treats `folder` as a sync root. Its registration outlives the
/// folder: one deleted and made again is an ordinary folder that is only registered.
pub fn is_root(folder: &Path) -> bool {
    let mut info = CF_SYNC_ROOT_BASIC_INFO::default();
    // SAFETY: the path is a valid wide string for the call, and `info` is a writable
    // CF_SYNC_ROOT_BASIC_INFO of the size passed.
    let asked = unsafe {
        CfGetSyncRootInfoByPath(
            &HSTRING::from(folder),
            CF_SYNC_ROOT_INFO_BASIC,
            (&mut info as *mut CF_SYNC_ROOT_BASIC_INFO).cast(),
            size_of::<CF_SYNC_ROOT_BASIC_INFO>() as u32,
            None,
        )
    };
    !asked.is_err_and(|e| e.code() == ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT.to_hresult())
}

/// `path` in the form that Windows takes at any length, where it stops at 260 characters otherwise.
fn at_any_length(path: &Path) -> std::io::Result<HSTRING> {
    let path = std::path::absolute(path)?.to_string_lossy().into_owned();
    Ok(match (path.starts_with(r"\\?\"), path.strip_prefix(r"\\")) {
        (true, _) => path.into(),
        (_, Some(share)) => format!(r"\\?\UNC\{share}").into(),
        _ => format!(r"\\?\{path}").into(),
    })
}

/// `path` without short names such as `RUNNER~1`, which Windows never uses when it asks for a file.
pub fn long_name(path: &Path) -> PathBuf {
    let short = HSTRING::from(path);
    let mut name = vec![0u16; 1024];
    loop {
        // SAFETY: `short` is NUL-terminated and the buffer writable for its whole length, both for the call.
        let len = unsafe { GetLongPathNameW(&short, Some(&mut name)) } as usize;
        match len {
            0 => return path.to_path_buf(),
            // Too long for the buffer: that is the length needed.
            _ if len >= name.len() => name.resize(len + 1, 0),
            _ => return PathBuf::from(OsString::from_wide(&name[..len])),
        }
    }
}

/// Rename an item unless something has the new name: the standard library's rename puts it in
/// the place of a file that a program made there a moment ago.
pub fn rename_to_free(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (at_any_length(from)?, at_any_length(to)?);
    // SAFETY: both names are NUL-terminated and outlive the call.
    let moved = unsafe { MoveFileExW(&from, &to, MOVE_FILE_FLAGS::default()) };
    moved.map_err(std::io::Error::other)
}

/// Mark a placeholder in sync again. WRITE_DAC is enough for that and, unlike write
/// access, is granted on a read-only file (one someone else is editing).
pub fn mark_in_sync(path: &Path) -> std::io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES | WRITE_DAC)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    // SAFETY: the handle is open for as long as `file` lives, and no USN is passed back.
    unsafe { CfSetInSyncState(HANDLE(file.as_raw_handle()), CF_IN_SYNC_STATE_IN_SYNC, CF_SET_IN_SYNC_FLAG_NONE, None) }
        .map_err(std::io::Error::other)
}

/// Whether a folder's contents are on disk (a folder placeholder never browsed is not).
pub fn is_populated(path: &Path) -> bool {
    open(path).and_then(|f| partial(&f)).is_ok_and(|p| !p)
}

/// A placeholder's state; `None` for an ordinary file or folder.
pub fn state(path: &Path) -> std::io::Result<Option<State>> {
    let file = open(path)?;
    // u64 words keep the buffer aligned for the struct Windows writes into it.
    let mut words = vec![0u64; (size_of::<CF_PLACEHOLDER_STANDARD_INFO>() + MAX_IDENTITY).div_ceil(8)];
    let len = (words.len() * 8) as u32;
    let mut returned = 0u32;
    // SAFETY: the buffer is writable for `len` bytes and outlives the call, and the
    // file stays open until it drops at the end of this function.
    let result = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(file.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            words.as_mut_ptr().cast(),
            len,
            Some(&mut returned),
        )
    };
    match result {
        Ok(()) => {}
        Err(err) if err.code() == ERROR_NOT_A_CLOUD_FILE.to_hresult() => return Ok(None),
        // Nothing answers on a disk that Cloud Files is not running on yet; a placeholder shows there as what it is.
        Err(err)
            if err.code() == ERROR_INVALID_FUNCTION.to_hresult()
                && file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 =>
        {
            return Ok(None);
        }
        Err(err) => return Err(std::io::Error::other(err)),
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let in_sync = read_u32(&bytes, offset_of!(CF_PLACEHOLDER_STANDARD_INFO, InSyncState))
        .is_some_and(|s| s as i32 == CF_IN_SYNC_STATE_IN_SYNC.0);
    let start = offset_of!(CF_PLACEHOLDER_STANDARD_INFO, FileIdentity);
    let length = read_u32(&bytes, offset_of!(CF_PLACEHOLDER_STANDARD_INFO, FileIdentityLength)).unwrap_or(0) as usize;
    let end = (start + length).min(returned as usize).min(bytes.len());
    let identity = bytes.get(start..end).unwrap_or_default().to_vec();
    // Unread, it counts as changed, so nothing is thrown away.
    let changed = read_i64(&bytes, offset_of!(CF_PLACEHOLDER_STANDARD_INFO, ModifiedDataSize)).unwrap_or(i64::MAX);
    let pin = match read_u32(&bytes, offset_of!(CF_PLACEHOLDER_STANDARD_INFO, PinState)).map(|p| CF_PIN_STATE(p as i32))
    {
        Some(CF_PIN_STATE_PINNED) => Pin::Keep,
        Some(CF_PIN_STATE_UNPINNED) => Pin::Free,
        _ => Pin::Unset,
    };
    Ok(Some(State { identity, in_sync, partial: partial(&file)?, changed, pin }))
}
