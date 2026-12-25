use std::path::Path;

use drivevfs_core::config::VfsBackend;
use drivevfs_core::error::CoreResult;

#[cfg(target_os = "linux")]
pub mod attr;
#[cfg(target_os = "linux")]
pub mod fs;
#[cfg(target_os = "linux")]
pub mod mount;
pub mod nfs;
pub mod util;

#[cfg(target_os = "linux")]
pub use fs::DriveFs;
#[cfg(target_os = "linux")]
pub use mount::mount_unprivileged;
pub use nfs::{mount_nfs_loopback, start_nfs_server, DriveNfs, NfsMountHandle, NfsServerHandle};

pub enum VfsMountHandle {
    #[cfg(target_os = "linux")]
    Fuse3(fuse3::raw::MountHandle),
    Nfs(NfsMountHandle),
}

impl VfsMountHandle {
    pub async fn unmount(self) -> CoreResult<()> {
        match self {
            #[cfg(target_os = "linux")]
            Self::Fuse3(h) => h.unmount().await.map_err(drivevfs_core::error::CoreError::Io),
            Self::Nfs(h) => h.unmount().await,
        }
    }
}

pub async fn mount_vfs(
    backend: VfsBackend,
    nfs: DriveNfs,
    mount_point: &Path,
    read_only: bool,
    uid: u32,
    gid: u32,
) -> CoreResult<VfsMountHandle> {
    match backend.resolve() {
        VfsBackend::Nfs => {
            let handle = mount_nfs_loopback(nfs, mount_point, read_only).await?;
            Ok(VfsMountHandle::Nfs(handle))
        }
        #[cfg(target_os = "linux")]
        VfsBackend::Fuse3 => {
            let fs = DriveFs::new(
                nfs.store().clone(),
                nfs.cache().clone(),
                nfs.sync_notify().clone(),
                read_only,
                uid,
                gid,
            );
            let handle = mount_unprivileged(fs, mount_point, read_only).await?;
            Ok(VfsMountHandle::Fuse3(handle))
        }
        #[cfg(not(target_os = "linux"))]
        VfsBackend::Fuse3 => {
            let _ = (nfs, mount_point, read_only, uid, gid);
            Err(drivevfs_core::error::CoreError::InvalidConfig(
                "fuse3 backend is only available on Linux; configure vfs_backend = \"nfs\" or \"auto\""
                    .into(),
            ))
        }
        VfsBackend::Auto => unreachable!("VfsBackend::resolve never returns Auto"),
    }
}
