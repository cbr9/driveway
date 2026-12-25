use std::time::Duration;

use fuse3::raw::reply::FileAttr;
use fuse3::{FileType, Timestamp};

use drivevfs_core::gdoc::render_gdoc_desktop_stub;
use drivevfs_core::model::NodeKind;
use drivevfs_store::NodeRow;

pub const DEFAULT_TTL: Duration = Duration::from_secs(1);

pub fn node_to_file_attr(node: &NodeRow, uid: u32, gid: u32) -> FileAttr {
    let (kind, perm, size, nlink) = match node.kind {
        NodeKind::Folder => {
            let perm = if node.read_only { 0o555 } else { 0o755 };
            (FileType::Directory, perm, 0, 2)
        }
        NodeKind::VirtualFolder => (FileType::Directory, 0o555, 0, 2),
        NodeKind::File => {
            let perm = if node.read_only { 0o444 } else { 0o644 };
            (FileType::RegularFile, perm, node.size, 1)
        }
        NodeKind::GoogleDocStub => {
            let sz = render_gdoc_desktop_stub(
                &node.name,
                &node.mime_type,
                node.web_view_link.as_deref(),
                &node.remote_id,
            )
            .len() as u64;
            (FileType::RegularFile, 0o444, sz, 1)
        }
        NodeKind::Shortcut => (FileType::Symlink, 0o777, 64, 1),
    };

    FileAttr {
        ino: node.inode,
        size,
        blocks: size.div_ceil(512),
        atime: Timestamp::new(node.last_accessed_at.max(node.mtime), 0),
        mtime: Timestamp::new(node.mtime, 0),
        ctime: Timestamp::new(node.ctime, 0),
        kind,
        perm,
        nlink,
        uid,
        gid,
        rdev: 0,
        blksize: 4096,
    }
}

pub fn node_to_fuse_file_type(kind: NodeKind) -> FileType {
    match kind {
        NodeKind::Folder | NodeKind::VirtualFolder => FileType::Directory,
        NodeKind::File | NodeKind::GoogleDocStub => FileType::RegularFile,
        NodeKind::Shortcut => FileType::Symlink,
    }
}
