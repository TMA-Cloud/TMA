//! Fill a fresh demo server through its public API, as a person would: the
//! first sign-up becomes the administrator, then storage, settings, more users,
//! sub-users with different permissions, files, stars, links and the trash.

use tma_client::{ApiResult, Client, ListQuery, Progress, Source, UploadFile, UploadOptions, View};
use tma_core::api::{CreateSubUserRequest, FileItem, StorageSettingsInput};

use super::content::{self, Sample};

/// Every demo account shares this password; the instance is local and throwaway.
pub const PASSWORD: &str = "demo-password";

/// Who the demo has, as (role, name, email), in the order they are created.
pub const ACCOUNTS: [(&str, &str, &str); 4] = [
    ("first user (administrator)", "Alex Morgan", "admin@demo.test"),
    ("member, 1 GB storage limit", "Jordan Lee", "jordan@demo.test"),
    ("sub-user of Alex: download, upload, modify, share", "Sam Rivera", "editor@demo.test"),
    ("sub-user of Alex: download only", "Riley Chen", "viewer@demo.test"),
];

/// Where the bucket from docker-compose.demo.yml is reached from the server.
pub struct Bucket {
    pub endpoint: String,
}

fn err(e: tma_client::ApiError) -> String {
    e.to_string()
}

/// Seed `url` unless the administrator already has files; true when it seeded.
pub async fn seed(url: &str, bucket: &Bucket) -> Result<bool, String> {
    let admin = Client::new(url).map_err(err)?;
    if admin.login(ACCOUNTS[0].2, PASSWORD, None).await.is_ok() {
        let stats = admin.stats().await.map_err(err)?;
        if stats.total_files > 0 {
            return Ok(false);
        }
    } else {
        admin.signup(Some(ACCOUNTS[0].1), ACCOUNTS[0].2, PASSWORD).await.map_err(err)?;
    }
    configure(&admin, bucket).await.map_err(|e| format!("settings: {e}"))?;
    upload_all(&admin, content::admin_files()).await.map_err(|e| format!("files: {e}"))?;
    organize(&admin).await.map_err(|e| format!("stars, links and trash: {e}"))?;
    sub_users(&admin).await.map_err(|e| format!("sub-users: {e}"))?;

    let member = Client::new(url).map_err(err)?;
    let user = member.signup(Some(ACCOUNTS[1].1), ACCOUNTS[1].2, PASSWORD).await.map_err(err)?;
    upload_all(&member, content::member_files()).await.map_err(|e| format!("member files: {e}"))?;
    admin.set_storage_limit(&user.id, Some(1 << 30)).await.map_err(err)?;
    Ok(true)
}

/// A fresh session token for the first user, for the desktop app to start signed in.
pub async fn session(url: &str) -> Option<String> {
    let client = Client::new(url).ok()?;
    client.login(ACCOUNTS[0].2, PASSWORD, None).await.ok()?;
    client.session_token()
}

/// Storage first (uploads need it), then sign-ups open so the sign-up page works too.
async fn configure(admin: &Client, bucket: &Bucket) -> ApiResult<()> {
    let storage = StorageSettingsInput {
        provider: "s3".into(),
        endpoint: Some(bucket.endpoint.clone()),
        region: Some("us-east-1".into()),
        bucket: Some("tma-demo".into()),
        force_path_style: Some(true),
        access_key_id: Some("tmademokey".into()),
        secret_access_key: Some("tmademosecret123".into()),
        expected_version: None,
    };
    admin.save_storage_config(&storage).await?;
    admin.set_signup(true).await?;
    admin.save_max_upload(2 << 30).await?;
    Ok(())
}

async fn upload_all(client: &Client, files: Vec<Sample>) -> ApiResult<Vec<FileItem>> {
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        let size = file.bytes.len() as u64;
        let upload = UploadFile {
            name: file.name.into(),
            size,
            source: Source::Bytes(file.bytes.into()),
            modified_ms: None,
            relative_dir: Some(file.dir.into()).filter(|d: &String| !d.is_empty()),
        };
        items.push(client.upload(&upload, &UploadOptions::default(), Progress::new(size)).await?);
    }
    Ok(items)
}

async fn root(client: &Client) -> ApiResult<Vec<FileItem>> {
    Ok(client.list(&View::Folder(None), &ListQuery::default()).await?.files)
}

fn ids(items: &[FileItem], names: &[&str]) -> Vec<String> {
    items.iter().filter(|i| names.contains(&i.name.as_str())).map(|i| i.id.clone()).collect()
}

/// Star two folders, share one by link, and leave a file in the trash.
async fn organize(admin: &Client) -> ApiResult<()> {
    let top = root(admin).await?;
    admin.star(&ids(&top, &["Documents", "Welcome.md"]), true).await?;
    admin.share(&ids(&top, &["Photos"]), true, None).await?;
    let queued = admin.trash(&ids(&top, &["Old draft.txt"])).await?;
    admin.settle(&queued).await
}

async fn sub_users(admin: &Client) -> ApiResult<()> {
    let grants: [&[&str]; 2] = [&["files.download", "files.upload", "files.edit", "files.share"], &["files.download"]];
    for ((_, name, email), permissions) in ACCOUNTS[2..].iter().zip(grants) {
        let request = CreateSubUserRequest {
            email: (*email).into(),
            password: PASSWORD.into(),
            name: (*name).into(),
            permissions: permissions.iter().map(|p| (*p).to_string()).collect(),
        };
        admin.create_sub_user(&request).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_are_distinct_and_permissions_known() {
        let mut emails: Vec<&str> = ACCOUNTS.iter().map(|a| a.2).collect();
        emails.sort_unstable();
        emails.dedup();
        assert_eq!(emails.len(), ACCOUNTS.len());
        assert!(tma_core::Permission::from_key("files.share").is_some());
    }
}
