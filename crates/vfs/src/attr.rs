use std::time::Duration;

use fuse3::raw::reply::FileAttr;
use fuse3::{FileType, Timestamp};

use driveway_core::gdoc::render_gdoc_desktop_stub;
use driveway_core::model::{LocalState, NodeKind};
use driveway_store::NodeRow;

pub const DEFAULT_TTL: Duration = Duration::from_secs(1);

pub fn node_to_file_attr(node: &NodeRow, cached_bytes: u64, uid: u32, gid: u32) -> FileAttr {
    let (kind, perm, size, nlink, blocks) = match node.kind {
        NodeKind::Folder => {
            let perm = if node.read_only { 0o555 } else { 0o755 };
            (FileType::Directory, perm, 0, 2, 0)
        }
        NodeKind::VirtualFolder => (FileType::Directory, 0o555, 0, 2, 0),
        NodeKind::File => {
            let perm = if node.read_only { 0o444 } else { 0o644 };
            let blocks = match node.local_state {
                LocalState::CloudOnly => 0,
                LocalState::Dirty | LocalState::Syncing | LocalState::Conflict => {
                    node.size.div_ceil(512)
                }
                LocalState::Cached | LocalState::Pinned => cached_bytes.div_ceil(512),
            };
            (FileType::RegularFile, perm, node.size, 1, blocks)
        }
        NodeKind::GoogleDocStub => {
            let sz = render_gdoc_desktop_stub(
                &node.name,
                &node.mime_type,
                node.web_view_link.as_deref(),
                &node.remote_id,
            )
            .len() as u64;
            (FileType::RegularFile, 0o444, sz, 1, 0)
        }
        NodeKind::Shortcut => (FileType::Symlink, 0o777, 64, 1, 0),
    };

    FileAttr {
        ino: node.inode,
        size,
        blocks,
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
