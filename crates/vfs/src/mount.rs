use std::path::Path;

use fuse3::raw::{MountHandle, Session};
use fuse3::MountOptions;

use drivevfs_core::error::{CoreError, CoreResult};

use crate::fs::DriveFs;

pub async fn mount_unprivileged(
    fs: DriveFs,
    mount_point: &Path,
    read_only: bool,
) -> CoreResult<MountHandle> {
    std::fs::create_dir_all(mount_point)?;
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };

    let mut opts = MountOptions::default();
    opts.uid(uid)
        .gid(gid)
        .read_only(read_only)
        .fs_name("drivevfs");

    Session::new(opts)
        .mount_with_unprivileged(fs, mount_point)
        .await
        .map_err(|e| CoreError::Io(e))
}
