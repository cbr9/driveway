use std::path::Path;

use fuse3::raw::{MountHandle, Session};
use fuse3::MountOptions;

use drivevfs_core::error::{CoreError, CoreResult};

use crate::fs::DriveFs;

pub fn cleanup_stale_mount(mount_point: &Path) {
    if let Err(err) = std::fs::metadata(mount_point) {
        if err.raw_os_error() == Some(libc::ENOTCONN) {
            tracing::warn!(mount_point = ?mount_point, "detected stale FUSE mount; unmounting lazily");
            let _ = std::process::Command::new("fusermount3")
                .args(["-uz"])
                .arg(mount_point)
                .status();
        }
    }
}

pub async fn mount_unprivileged(
    fs: DriveFs,
    mount_point: &Path,
    read_only: bool,
) -> CoreResult<MountHandle> {
    cleanup_stale_mount(mount_point);
    std::fs::create_dir_all(mount_point)?;
    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };

    let mut opts = MountOptions::default();
    opts.uid(uid)
        .gid(gid)
        .read_only(read_only)
        .force_readdir_plus(true)
        .fs_name("drivevfs");

    Session::new(opts)
        .mount_with_unprivileged(fs, mount_point)
        .await
        .map_err(CoreError::Io)
}
