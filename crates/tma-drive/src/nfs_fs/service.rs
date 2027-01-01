//! The drive as the NFS library asks for it: each request runs on a thread of its own.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use nfsserve::nfs::{fattr3, fileid3, filename3, nfs_fh3, nfspath3, nfsstat3, sattr3};
use nfsserve::vfs::{NFSFileSystem, ReadDirResult, VFSCapabilities};

use super::{How, Inner};
use crate::ids::ROOT_ID;

/// Run a blocking core call off the async server: the core waits on the
/// network itself, which must not happen on the server's runtime threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, nfsstat3> + Send + 'static) -> Result<T, nfsstat3> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("cloud-drive-nfs".into())
        .spawn(move || {
            let _ = tx.send(f());
        })
        .map_err(|_| nfsstat3::NFS3ERR_SERVERFAULT)?;
    rx.await.unwrap_or(Err(nfsstat3::NFS3ERR_SERVERFAULT))
}

#[derive(Clone)]
pub(super) struct CloudNfs(pub Arc<Inner>);

impl CloudNfs {
    /// The drive, for anything but the attributes a mount asks for. Before it is mounted the
    /// answer is "later", which the system's client waits for.
    fn drive(&self) -> Result<Arc<Inner>, nfsstat3> {
        if self.0.mounted.load(Ordering::Acquire) { Ok(self.0.clone()) } else { Err(nfsstat3::NFS3ERR_JUKEBOX) }
    }
}

#[async_trait]
impl NFSFileSystem for CloudNfs {
    fn capabilities(&self) -> VFSCapabilities {
        VFSCapabilities::ReadWrite
    }

    fn root_dir(&self) -> fileid3 {
        ROOT_ID
    }

    fn id_to_fh(&self, id: fileid3) -> nfs_fh3 {
        nfs_fh3 { data: [self.0.secret.as_slice(), &id.to_le_bytes()].concat() }
    }

    fn fh_to_id(&self, handle: &nfs_fh3) -> Result<fileid3, nfsstat3> {
        let (secret, id) = handle.data.split_at_checked(self.0.secret.len()).ok_or(nfsstat3::NFS3ERR_BADHANDLE)?;
        // Every byte is compared, so the time taken tells nothing about the secret.
        let differs = secret.iter().zip(&self.0.secret).fold(0, |d, (a, b)| d | (a ^ b));
        match id.try_into() {
            Ok(id) if differs == 0 => Ok(u64::from_le_bytes(id)),
            _ => Err(nfsstat3::NFS3ERR_BADHANDLE),
        }
    }

    /// Called for a MOUNT request.
    async fn path_to_id(&self, path: &[u8]) -> Result<fileid3, nfsstat3> {
        if path != self.0.export.as_bytes() || self.0.taken.swap(true, Ordering::Relaxed) {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        Ok(ROOT_ID)
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let (fs, name) = (self.drive()?, filename3::from(filename.0.clone()));
        blocking(move || fs.lookup(dirid, &name)).await
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let fs = self.0.clone();
        blocking(move || fs.getattr(id)).await
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let fs = self.drive()?;
        blocking(move || fs.setattr(id, setattr)).await
    }

    async fn read(&self, id: fileid3, offset: u64, count: u32) -> Result<(Vec<u8>, bool), nfsstat3> {
        let fs = self.drive()?;
        blocking(move || fs.read(id, offset, count)).await
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let (fs, data) = (self.drive()?, data.to_vec());
        blocking(move || fs.write(id, offset, &data)).await
    }

    async fn create(&self, dirid: fileid3, filename: &filename3, attr: sattr3) -> Result<(fileid3, fattr3), nfsstat3> {
        let (fs, name) = (self.drive()?, filename3::from(filename.0.clone()));
        blocking(move || fs.create(dirid, &name, How::Unchecked(attr.size))).await
    }

    async fn create_exclusive(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let (fs, name) = (self.drive()?, filename3::from(filename.0.clone()));
        blocking(move || fs.create(dirid, &name, How::Exclusive).map(|(id, _)| id)).await
    }

    async fn mkdir(&self, dirid: fileid3, dirname: &filename3) -> Result<(fileid3, fattr3), nfsstat3> {
        let (fs, name) = (self.drive()?, filename3::from(dirname.0.clone()));
        blocking(move || fs.mkdir(dirid, &name)).await
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        let (fs, name) = (self.drive()?, filename3::from(filename.0.clone()));
        blocking(move || fs.remove(dirid, &name)).await
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        let fs = self.drive()?;
        let (from, to) = (filename3::from(from_filename.0.clone()), filename3::from(to_filename.0.clone()));
        blocking(move || fs.rename(from_dirid, &from, to_dirid, &to)).await
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let fs = self.drive()?;
        blocking(move || fs.readdir(dirid, start_after, max_entries)).await
    }

    async fn symlink(
        &self,
        _dirid: fileid3,
        _linkname: &filename3,
        _symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }

    async fn readlink(&self, _id: fileid3) -> Result<nfspath3, nfsstat3> {
        Err(nfsstat3::NFS3ERR_NOTSUPP)
    }
}
