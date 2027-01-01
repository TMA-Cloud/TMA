//! Which file is at a path, and where a file went: Windows names each by a number that stays
//! with it when it is renamed or moved.
#![expect(unsafe_code, reason = "finds files by their number through the Win32 API")]

use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, HANDLE};
use windows::Win32::Storage::FileSystem::{
    ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_128, FILE_ID_DESCRIPTOR, FILE_ID_DESCRIPTOR_0,
    FILE_ID_INFO, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileIdInfo,
    GETFINALPATHNAMEBYHANDLE_FLAGS, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, OpenFileById,
};

use super::state::open;

/// The number of a file or folder. It stays the same under another name, and a new file never
/// gets the one of a deleted file.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId([u8; 16]);

pub fn file_id(path: &Path) -> std::io::Result<FileId> {
    id_of(&open(path)?)
}

pub(super) fn id_of(file: &std::fs::File) -> std::io::Result<FileId> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: `info` is a writable FILE_ID_INFO of the size passed, and the handle is open
    // for as long as `file` lives.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .map_err(std::io::Error::other)?;
    Ok(FileId(info.FileId.Identifier))
}

/// The path Windows has for an open file.
fn path_of(file: HANDLE) -> std::io::Result<PathBuf> {
    let mut name = vec![0u16; 1024];
    loop {
        // SAFETY: the buffer is writable for its whole length, and the caller holds the handle open.
        let len = unsafe { GetFinalPathNameByHandleW(file, &mut name, GETFINALPATHNAMEBYHANDLE_FLAGS(0)) } as usize;
        match len {
            0 => return Err(std::io::Error::last_os_error()),
            // Too long for the buffer: that is the length needed.
            _ if len >= name.len() => name.resize(len + 1, 0),
            _ => return Ok(PathBuf::from(OsString::from_wide(&name[..len]))),
        }
    }
}

/// Where in the folder `root` the file `id` is now; `None` when it was deleted or left it.
pub fn find_file(root: &Path, id: FileId) -> std::io::Result<Option<PathBuf>> {
    let volume = open(root)?;
    let wanted = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: ExtendedFileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { ExtendedFileId: FILE_ID_128 { Identifier: id.0 } },
    };
    // SAFETY: the descriptor is a whole one of the size it names, and any handle on the volume
    // serves as the hint, here the folder's, open until this function returns.
    let opened = unsafe {
        OpenFileById(
            HANDLE(volume.as_raw_handle()),
            &wanted,
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    };
    let file = match opened {
        // SAFETY: a handle just opened that nothing else owns.
        Ok(file) => unsafe { OwnedHandle::from_raw_handle(file.0) },
        // Windows calls the number of a file that is gone a wrong parameter.
        Err(e) if [ERROR_INVALID_PARAMETER, ERROR_FILE_NOT_FOUND].iter().any(|gone| e.code() == gone.to_hresult()) => {
            return Ok(None);
        }
        Err(e) => return Err(std::io::Error::other(e)),
    };
    let (top, now) = (path_of(HANDLE(volume.as_raw_handle()))?, path_of(HANDLE(file.as_raw_handle()))?);
    // By what Windows calls both: `root` may be spelled in another way.
    Ok(now.strip_prefix(&top).ok().map(|below| root.join(below)))
}
