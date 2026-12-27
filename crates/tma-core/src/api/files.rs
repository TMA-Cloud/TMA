//! Files, folders, uploads, shares and live events.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ItemType {
    #[default]
    File,
    Folder,
}

impl ItemType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Folder => "folder",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("folder") { Self::Folder } else { Self::File }
    }
}

/// One row of a listing. Folders report their aggregate size.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FileItem {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(with = "crate::time::wire")]
    pub modified: Timestamp,
    #[serde(rename = "accessedAt", default, with = "crate::time::wire::option")]
    pub accessed_at: Option<Timestamp>,
    #[serde(rename = "sharedAt", default, with = "crate::time::wire::option")]
    pub shared_at: Option<Timestamp>,
    #[serde(rename = "mimeType", default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub shared: bool,
    /// Share expiry: `null` while unshared or shared without expiry.
    #[serde(rename = "expiresAt", default, with = "crate::time::wire::option")]
    pub expires_at: Option<Timestamp>,
    #[serde(
        rename = "deletedAt",
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::time::wire::option"
    )]
    pub deleted_at: Option<Timestamp>,
    #[serde(rename = "parentId", default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Raised by every content replace; a save names the one it started from
    /// (`baseVersion`) so a stale copy is refused rather than overwriting.
    #[serde(rename = "contentVersion", default)]
    pub content_version: i64,
    /// Who is editing it in a desktop app or the browser right now, when someone is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<FileLock>,
    /// Who opened the file last; only Recent files reports it.
    #[serde(rename = "openedBy", default, skip_serializing_if = "Option::is_none")]
    pub opened_by: Option<Opener>,
    /// Echo of the uploader's per-file id in a bulk upload response.
    #[serde(rename = "clientId", default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// An edit lock: someone has the file open for editing in a desktop app. It is a
/// lease the app renews, gone by `expiresAt` if the app stops renewing it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileLock {
    pub user_id: String,
    /// The display name, or the email when the user has no name.
    pub name: String,
    #[serde(with = "crate::time::wire")]
    pub since: Timestamp,
    #[serde(with = "crate::time::wire")]
    pub expires_at: Timestamp,
    /// The desktop install holding it, so the same person on another computer is kept out too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
}

/// The start of a lock's `deviceId` when a TMA Office tab in the browser holds it.
pub const BROWSER_DEVICE_PREFIX: &str = "browser-";

impl FileLock {
    /// Held by an editing session in the browser rather than a desktop app.
    pub fn in_browser(&self) -> bool {
        self.device_id.as_deref().is_some_and(|d| d.starts_with(BROWSER_DEVICE_PREFIX))
    }
}

/// The answer to taking a lock: `acquired`, or who holds it instead.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockResponse {
    pub acquired: bool,
    pub lock: FileLock,
}

/// Folders whose listing changed since a cursor (`GET /api/files/changes`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Changes {
    /// Ask with this next time. A string: it can pass the 2^53 a JSON number holds exactly.
    pub cursor: String,
    /// The folders to list again; `None` is the root. A folder may repeat on the next answer.
    pub folders: Vec<Option<String>>,
    /// No usable cursor (none, pruned, or too much changed): list everything again.
    pub reset: bool,
}

/// A signed-in identity that opened a file: the account itself or one of its sub-users.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Opener {
    pub id: String,
    /// The display name, or the email when the user has no name.
    pub name: String,
}

impl FileItem {
    pub fn is_folder(&self) -> bool {
        self.item_type == ItemType::Folder
    }
}

/// Dashboard counts.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FileStats {
    pub total_files: i64,
    pub total_folders: i64,
    pub shared_count: i64,
    pub starred_count: i64,
}

/// Recursive totals shown for a folder in Get Info.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FolderInfo {
    pub total_size: i64,
    pub file_count: i64,
    pub folder_count: i64,
}

/// Get Info: the item, its location and, for folders, recursive totals.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileInfo {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub size: Option<i64>,
    #[serde(with = "crate::time::wire")]
    pub modified: Timestamp,
    #[serde(default, with = "crate::time::wire::option")]
    pub accessed_at: Option<Timestamp>,
    #[serde(default)]
    pub starred: bool,
    #[serde(default)]
    pub shared: bool,
    #[serde(default, with = "crate::time::wire::option")]
    pub shared_at: Option<Timestamp>,
    #[serde(default, with = "crate::time::wire::option")]
    pub expires_at: Option<Timestamp>,
    /// What a replacement names as `baseVersion`.
    #[serde(default)]
    pub content_version: i64,
    #[serde(default)]
    pub location_path: Vec<String>,
    /// The ids of the `location_path` folders, so the app can open the item's folder with its crumbs.
    #[serde(default)]
    pub location_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_info: Option<FolderInfo>,
}

/// A file the uploader refused or the server failed to store.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UploadFailure {
    pub file_name: String,
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

/// Result of `POST /api/files/upload/bulk`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BulkUploadResponse {
    pub files: Vec<FileItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<Vec<UploadFailure>>,
    pub total: usize,
    pub successful: usize,
    pub failed_count: usize,
}

/// `{ links: { fileId: url } }` from share and link endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareLinks {
    #[serde(default)]
    pub links: std::collections::BTreeMap<String, String>,
}

/// Body of `POST /api/files/share`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShareRequest {
    pub ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<bool>,
    /// "7d", "30d" or "never".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry: Option<String>,
}

/// Storage figures for the signed-in account; `total`/`free` are null when unlimited.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageUsage {
    pub used: i64,
    #[serde(default)]
    pub total: Option<i64>,
    #[serde(default)]
    pub free: Option<i64>,
}

/// One entry of a public shared-folder page (`Accept: application/json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SharedItem {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub size: Option<i64>,
}

/// A page of a public shared folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SharedPage {
    pub items: Vec<SharedItem>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// Envelope of a server-sent file event.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FileEvent {
    #[serde(rename = "type")]
    pub event_type: String,
}

impl FileEvent {
    /// Handshake and errors carry no change worth refreshing for.
    pub fn is_change(&self) -> bool {
        !matches!(self.event_type.as_str(), "connected" | "error")
    }
}

/// Sortable listing columns, as the API names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortBy {
    #[serde(rename = "name")]
    Name,
    #[serde(rename = "size")]
    Size,
    #[default]
    #[serde(rename = "modified")]
    Modified,
    #[serde(rename = "accessedAt")]
    AccessedAt,
    #[serde(rename = "deletedAt")]
    DeletedAt,
}

impl SortBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Size => "size",
            Self::Modified => "modified",
            Self::AccessedAt => "accessedAt",
            Self::DeletedAt => "deletedAt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "name" => Self::Name,
            "size" => Self::Size,
            "modified" => Self::Modified,
            "accessedAt" => Self::AccessedAt,
            "deletedAt" => Self::DeletedAt,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortOrder {
    #[serde(rename = "ASC")]
    Asc,
    #[default]
    #[serde(rename = "DESC")]
    Desc,
}

impl SortOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "ASC" => Some(Self::Asc),
            "DESC" => Some(Self::Desc),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(second: i64, nanos: i32) -> Timestamp {
        Timestamp::new(second, nanos).unwrap()
    }

    /// Timestamps go out exactly as chrono wrote them, so clients built before
    /// the move to jiff keep reading listings.
    #[test]
    fn wire_timestamps() {
        let item = FileItem {
            modified: at(1_700_000_000, 123_456_000),
            shared_at: Some(at(1_700_000_000, 120_000_000)),
            expires_at: Some(at(1_700_000_000, 0)),
            deleted_at: Some(at(1_700_000_000, 1)),
            lock: Some(FileLock {
                since: at(1_700_000_000, 0),
                expires_at: at(1_700_000_060, 0),
                ..FileLock::default()
            }),
            ..FileItem::default()
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["modified"], "2023-11-14T22:13:20.123456Z");
        assert_eq!(json["accessedAt"], serde_json::Value::Null);
        assert_eq!(json["sharedAt"], "2023-11-14T22:13:20.120Z");
        assert_eq!(json["expiresAt"], "2023-11-14T22:13:20Z");
        assert_eq!(json["deletedAt"], "2023-11-14T22:13:20.000000001Z");
        assert_eq!(json["lock"]["since"], "2023-11-14T22:13:20Z");
        assert_eq!(json["lock"]["expiresAt"], "2023-11-14T22:14:20Z");
        assert_eq!(serde_json::from_value::<FileItem>(json).unwrap(), item);

        // Other offsets, as Postgres JSON writes them, read as the same instant.
        let old: FileItem = serde_json::from_str(
            r#"{"id":"1","name":"a","type":"file","modified":"2023-11-15T00:13:20.5+02:00","sharedAt":null}"#,
        )
        .unwrap();
        assert_eq!(old.modified, at(1_700_000_000, 500_000_000));
        assert_eq!((old.accessed_at, old.shared_at, old.expires_at), (None, None, None));
    }
}
