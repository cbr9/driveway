use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use chrono::Utc;
use fuse3::raw::reply::{
    DirectoryEntry, DirectoryEntryPlus, ReplyAttr, ReplyCreated, ReplyData, ReplyDirectory,
    ReplyDirectoryPlus, ReplyEntry, ReplyInit, ReplyOpen, ReplyStatFs, ReplyWrite, ReplyXAttr,
};
use fuse3::raw::{Filesystem, Request};
use fuse3::{Errno, FileType, Inode, SetAttr};
use futures_util::stream::{self, Stream};
use serde_json::json;
use tokio::sync::{Mutex, Notify};

use driveway_cache::BlockCache;
use driveway_core::error::CoreError;
use driveway_core::gdoc::render_gdoc_desktop_stub;
use driveway_core::mime::{drive_web_url, infer_mime_type};
use driveway_core::model::{
    CacheInvalidation, LocalState, NodeKind, PendingDeletionRecord, ROOT_INODE,
};
use driveway_store::{NodeRow, Store, UploadOpKind};

use crate::attr::{node_to_file_attr, node_to_fuse_file_type, DEFAULT_TTL};

#[derive(Debug, Clone)]
struct OpenHandle {
    inode: u64,
    generation: u64,
    writable: bool,
    dirty: bool,
    base_revision_id: Option<String>,
    base_md5: Option<String>,
}

type DeletionCallback = Arc<dyn Fn(PendingDeletionRecord) + Send + Sync>;

#[derive(Clone)]
pub struct DriveFs {
    store: Store,
    cache: Arc<BlockCache>,
    sync_notify: Arc<Notify>,
    read_only: bool,
    uid: u32,
    gid: u32,
    handles: Arc<Mutex<HashMap<u64, OpenHandle>>>,
    next_fh: Arc<AtomicU64>,
    kernel_notify: Arc<std::sync::Mutex<Option<fuse3::notify::Notify>>>,
    confirm_deletions: Arc<AtomicBool>,
    on_deletion_pending: Option<DeletionCallback>,
}

impl DriveFs {
    pub fn new(
        store: Store,
        cache: Arc<BlockCache>,
        sync_notify: Arc<Notify>,
        read_only: bool,
        uid: u32,
        gid: u32,
    ) -> Self {
        Self {
            store,
            cache,
            sync_notify,
            read_only,
            uid,
            gid,
            handles: Arc::new(Mutex::new(HashMap::new())),
            next_fh: Arc::new(AtomicU64::new(1)),
            kernel_notify: Arc::new(std::sync::Mutex::new(None)),
            confirm_deletions: Arc::new(AtomicBool::new(true)),
            on_deletion_pending: None,
        }
    }

    pub fn with_confirm_deletions(self, confirm: bool) -> Self {
        self.confirm_deletions.store(confirm, Ordering::Relaxed);
        self
    }

    pub fn set_confirm_deletions(&self, confirm: bool) {
        self.confirm_deletions.store(confirm, Ordering::Relaxed);
    }

    fn file_attr_for(&self, node: &NodeRow) -> fuse3::raw::reply::FileAttr {
        let cached_bytes = if node.kind == NodeKind::File
            && matches!(node.local_state, LocalState::Cached | LocalState::Pinned)
        {
            self.store
                .cached_bytes_for_inode(node.inode, node.generation)
                .unwrap_or(0)
        } else {
            0
        };
        node_to_file_attr(node, cached_bytes, self.uid, self.gid)
    }

    pub fn with_deletion_callback(mut self, cb: DeletionCallback) -> Self {
        self.on_deletion_pending = Some(cb);
        self
    }

    pub async fn invalidate_kernel(&self, ev: CacheInvalidation) {
        let maybe_notify = self
            .kernel_notify
            .lock()
            .expect("kernel_notify poisoned")
            .clone();
        let Some(notify) = maybe_notify else {
            return;
        };
        match ev {
            CacheInvalidation::Inode(ino) => notify.invalid_inode(ino, 0, 0).await,
            CacheInvalidation::Entry { parent, name } => {
                notify.invalid_entry(parent, OsString::from(name)).await
            }
            CacheInvalidation::Delete {
                parent,
                child,
                name,
            } => notify.delete(parent, child, OsString::from(name)).await,
        }
    }

    fn alloc_fh(&self) -> u64 {
        self.next_fh.fetch_add(1, Ordering::Relaxed)
    }

    fn map_err(e: CoreError) -> Errno {
        match e {
            CoreError::NotFound(_) => Errno::from(libc::ENOENT),
            CoreError::PermissionDenied(_) => Errno::from(libc::EACCES),
            CoreError::Io(io) => {
                if let Some(code) = io.raw_os_error() {
                    Errno::from(code)
                } else {
                    Errno::from(libc::EIO)
                }
            }
            _ => Errno::from(libc::EIO),
        }
    }

    fn get_node_or_enoent(&self, inode: u64) -> fuse3::Result<NodeRow> {
        self.store
            .get_node(inode)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))
    }

    fn check_writable_node(&self, node: &NodeRow) -> fuse3::Result<()> {
        if self.read_only {
            return Err(Errno::from(libc::EROFS));
        }
        if node.read_only
            || matches!(
                node.kind,
                NodeKind::VirtualFolder | NodeKind::GoogleDocStub | NodeKind::Shortcut
            )
        {
            return Err(Errno::from(libc::EACCES));
        }
        Ok(())
    }

    async fn flush_handle_if_dirty(&self, fh: u64) -> fuse3::Result<()> {
        let maybe_snapshot = {
            let mut map = self.handles.lock().await;
            let Some(h) = map.get_mut(&fh) else {
                return Ok(());
            };
            if !h.dirty {
                return Ok(());
            }
            h.dirty = false;
            Some((h.inode, h.base_revision_id.clone(), h.base_md5.clone()))
        };

        let Some((inode, base_rev, base_md5)) = maybe_snapshot else {
            return Ok(());
        };
        let node = self.get_node_or_enoent(inode)?;
        let (size, md5_hex, staging_path) =
            self.cache.finalize_dirty(inode).map_err(Self::map_err)?;
        let now = Utc::now().timestamp();
        self.store
            .mark_dirty(inode, size, now, Some(&md5_hex))
            .map_err(Self::map_err)?;
        self.store
            .cancel_content_uploads_for_inode(inode)
            .map_err(Self::map_err)?;

        let (op_kind, payload) = if node.is_local_only_id() {
            (
                UploadOpKind::CreateFile,
                json!({
                    "parent_inode": node.parent_inode.unwrap_or(ROOT_INODE),
                    "name": node.name,
                    "mime_type": node.mime_type,
                    "total_size": size,
                    "staging_path": staging_path.to_string_lossy(),
                    "local_md5": md5_hex,
                    "mtime": node.mtime,
                }),
            )
        } else {
            (
                UploadOpKind::UpdateContent,
                json!({
                    "remote_id": node.remote_id,
                    "name": node.name,
                    "mime_type": node.mime_type,
                    "total_size": size,
                    "staging_path": staging_path.to_string_lossy(),
                    "local_md5": md5_hex,
                    "mtime": node.mtime,
                    "base_revision_id": base_rev.or(node.revision_id),
                    "base_md5": base_md5,
                }),
            )
        };

        self.store
            .enqueue_upload(inode, op_kind, &payload.to_string())
            .map_err(Self::map_err)?;
        self.sync_notify.notify_one();
        Ok(())
    }

    fn compute_shortcut_target(&self, node: &NodeRow) -> fuse3::Result<OsString> {
        let target_remote = node
            .target_remote_id
            .as_deref()
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        let target_node = self
            .store
            .get_node_by_remote_id(target_remote)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        let target_path = self
            .store
            .inode_to_path(target_node.inode)
            .map_err(Self::map_err)?;
        let parent_path = if let Some(pi) = node.parent_inode {
            self.store.inode_to_path(pi).map_err(Self::map_err)?
        } else {
            "/".to_string()
        };

        let rel = relative_path(&parent_path, &target_path);
        Ok(OsString::from(rel))
    }

    fn build_readdir_entries(&self, parent: Inode, offset: i64) -> fuse3::Result<Vec<DirectoryEntry>> {
        let node = self.get_node_or_enoent(parent)?;
        if !node.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        let parent_ino = node.parent_inode.unwrap_or(ROOT_INODE);
        let children = self.store.list_children(parent).map_err(Self::map_err)?;

        let mut all = Vec::with_capacity(children.len() + 2);
        all.push(DirectoryEntry {
            inode: parent,
            kind: FileType::Directory,
            name: OsString::from("."),
            offset: 1,
        });
        all.push(DirectoryEntry {
            inode: parent_ino,
            kind: FileType::Directory,
            name: OsString::from(".."),
            offset: 2,
        });
        for (idx, child) in children.into_iter().enumerate() {
            all.push(DirectoryEntry {
                inode: child.inode,
                kind: node_to_fuse_file_type(child.kind),
                name: OsString::from(child.display_name),
                offset: (idx + 3) as i64,
            });
        }
        let skip = offset.max(0) as usize;
        Ok(all.into_iter().skip(skip).collect())
    }
}

fn relative_path(from_dir: &str, to_path: &str) -> String {
    let from_parts: Vec<&str> = from_dir.split('/').filter(|s| !s.is_empty()).collect();
    let to_parts: Vec<&str> = to_path.split('/').filter(|s| !s.is_empty()).collect();
    let mut common = 0usize;
    while common < from_parts.len()
        && common < to_parts.len()
        && from_parts[common] == to_parts[common]
    {
        common += 1;
    }
    let mut out = vec![".."; from_parts.len() - common];
    for part in &to_parts[common..] {
        out.push(part);
    }
    if out.is_empty() {
        ".".to_string()
    } else {
        out.join("/")
    }
}

fn is_write_flags(flags: u32) -> bool {
    let f = flags as i32;
    (f & libc::O_WRONLY) != 0 || (f & libc::O_RDWR) != 0 || (f & libc::O_TRUNC) != 0
}

impl Filesystem for DriveFs {
    async fn init(&self, _req: Request) -> fuse3::Result<ReplyInit> {
        let max_write = NonZeroU32::new(1024 * 1024).unwrap();
        Ok(ReplyInit::new(max_write))
    }

    async fn ready(&self, notify: fuse3::notify::Notify) {
        *self.kernel_notify.lock().expect("kernel_notify poisoned") = Some(notify);
    }

    async fn destroy(&self, _req: Request) {
        *self.kernel_notify.lock().expect("kernel_notify poisoned") = None;
    }

    async fn lookup(&self, _req: Request, parent: Inode, name: &OsStr) -> fuse3::Result<ReplyEntry> {
        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::ENOENT))?;
        let child = self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        let attr = self.file_attr_for(&child);
        Ok(ReplyEntry {
            ttl: DEFAULT_TTL,
            attr,
            generation: child.generation,
        })
    }

    async fn getattr(
        &self,
        _req: Request,
        inode: Inode,
        _fh: Option<u64>,
        _flags: u32,
    ) -> fuse3::Result<ReplyAttr> {
        let node = self.get_node_or_enoent(inode)?;
        Ok(ReplyAttr {
            ttl: DEFAULT_TTL,
            attr: self.file_attr_for(&node),
        })
    }

    async fn setattr(
        &self,
        _req: Request,
        inode: Inode,
        fh: Option<u64>,
        set_attr: SetAttr,
    ) -> fuse3::Result<ReplyAttr> {
        let node = self.get_node_or_enoent(inode)?;
        let req_mtime = set_attr.mtime.map(|t| t.sec);

        if let Some(new_size) = set_attr.size {
            self.check_writable_node(&node)?;
            let ts = req_mtime.unwrap_or_else(|| Utc::now().timestamp());
            self.cache
                .truncate(inode, new_size)
                .await
                .map_err(Self::map_err)?;
            self.store
                .update_node_size_mtime(inode, new_size, ts)
                .map_err(Self::map_err)?;
            if let Some(fh_val) = fh {
                let mut map = self.handles.lock().await;
                if let Some(h) = map.get_mut(&fh_val) {
                    h.dirty = true;
                }
            } else {
                // Standalone truncate without open handle: finalize & enqueue immediately.
                let (size, md5_hex, staging_path) =
                    self.cache.finalize_dirty(inode).map_err(Self::map_err)?;
                self.store
                    .mark_dirty(inode, size, ts, Some(&md5_hex))
                    .map_err(Self::map_err)?;
                self.store
                    .cancel_content_uploads_for_inode(inode)
                    .map_err(Self::map_err)?;
                let (op_kind, payload) = if node.is_local_only_id() {
                    (
                        UploadOpKind::CreateFile,
                        json!({
                            "parent_inode": node.parent_inode.unwrap_or(ROOT_INODE),
                            "name": node.name,
                            "mime_type": node.mime_type,
                            "total_size": size,
                            "staging_path": staging_path.to_string_lossy(),
                            "local_md5": md5_hex,
                            "mtime": ts,
                        }),
                    )
                } else {
                    (
                        UploadOpKind::UpdateContent,
                        json!({
                            "remote_id": node.remote_id,
                            "name": node.name,
                            "mime_type": node.mime_type,
                            "total_size": size,
                            "staging_path": staging_path.to_string_lossy(),
                            "local_md5": md5_hex,
                            "mtime": ts,
                            "base_revision_id": node.revision_id,
                            "base_md5": node.md5,
                        }),
                    )
                };
                self.store
                    .enqueue_upload(inode, op_kind, &payload.to_string())
                    .map_err(Self::map_err)?;
                self.sync_notify.notify_one();
            }
        } else if let Some(mtime) = req_mtime {
            self.check_writable_node(&node)?;
            self.store
                .update_node_mtime(inode, mtime)
                .map_err(Self::map_err)?;
            if !node.dirty && !node.is_local_only_id() {
                let payload = json!({
                    "remote_id": node.remote_id,
                    "mtime": mtime,
                });
                self.store
                    .enqueue_upload(inode, UploadOpKind::UpdateMetadata, &payload.to_string())
                    .map_err(Self::map_err)?;
                self.sync_notify.notify_one();
            }
        }
        let updated = self.get_node_or_enoent(inode)?;
        Ok(ReplyAttr {
            ttl: DEFAULT_TTL,
            attr: self.file_attr_for(&updated),
        })
    }

    async fn readlink(&self, _req: Request, inode: Inode) -> fuse3::Result<ReplyData> {
        let node = self.get_node_or_enoent(inode)?;
        if node.kind != NodeKind::Shortcut {
            return Err(Errno::from(libc::EINVAL));
        }
        let target = self.compute_shortcut_target(&node)?;
        use std::os::unix::ffi::OsStrExt;
        Ok(ReplyData {
            data: Bytes::copy_from_slice(target.as_bytes()),
        })
    }

    async fn opendir(&self, _req: Request, inode: Inode, _flags: u32) -> fuse3::Result<ReplyOpen> {
        let node = self.get_node_or_enoent(inode)?;
        if !node.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        Ok(ReplyOpen {
            fh: self.alloc_fh(),
            flags: 0,
        })
    }

    async fn readdir<'a>(
        &'a self,
        _req: Request,
        parent: Inode,
        _fh: u64,
        offset: i64,
    ) -> fuse3::Result<ReplyDirectory<impl Stream<Item = fuse3::Result<DirectoryEntry>> + Send + 'a>>
    {
        let items: Vec<fuse3::Result<DirectoryEntry>> = self
            .build_readdir_entries(parent, offset)?
            .into_iter()
            .map(Ok)
            .collect();
        Ok(ReplyDirectory {
            entries: stream::iter(items),
        })
    }

    async fn readdirplus<'a>(
        &'a self,
        _req: Request,
        parent: Inode,
        _fh: u64,
        offset: u64,
        _lock_owner: u64,
    ) -> fuse3::Result<
        ReplyDirectoryPlus<impl Stream<Item = fuse3::Result<DirectoryEntryPlus>> + Send + 'a>,
    > {
        let node = self.get_node_or_enoent(parent)?;
        if !node.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        let parent_ino = node.parent_inode.unwrap_or(ROOT_INODE);
        let parent_node = self.get_node_or_enoent(parent_ino)?;
        let children = self.store.list_children(parent).map_err(Self::map_err)?;

        let mut all = Vec::with_capacity(children.len() + 2);
        all.push(DirectoryEntryPlus {
            inode: node.inode,
            generation: node.generation,
            kind: FileType::Directory,
            name: OsString::from("."),
            offset: 1,
            attr: self.file_attr_for(&node),
            entry_ttl: DEFAULT_TTL,
            attr_ttl: DEFAULT_TTL,
        });
        all.push(DirectoryEntryPlus {
            inode: parent_node.inode,
            generation: parent_node.generation,
            kind: FileType::Directory,
            name: OsString::from(".."),
            offset: 2,
            attr: self.file_attr_for(&parent_node),
            entry_ttl: DEFAULT_TTL,
            attr_ttl: DEFAULT_TTL,
        });
        for (idx, child) in children.into_iter().enumerate() {
            let attr = self.file_attr_for(&child);
            all.push(DirectoryEntryPlus {
                inode: child.inode,
                generation: child.generation,
                kind: attr.kind,
                name: OsString::from(child.display_name),
                offset: (idx + 3) as i64,
                attr,
                entry_ttl: DEFAULT_TTL,
                attr_ttl: DEFAULT_TTL,
            });
        }
        let skip = offset as usize;
        let items: Vec<fuse3::Result<DirectoryEntryPlus>> =
            all.into_iter().skip(skip).map(Ok).collect();
        Ok(ReplyDirectoryPlus {
            entries: stream::iter(items),
        })
    }

    async fn releasedir(
        &self,
        _req: Request,
        _inode: Inode,
        _fh: u64,
        _flags: u32,
    ) -> fuse3::Result<()> {
        Ok(())
    }

    async fn open(&self, _req: Request, inode: Inode, flags: u32) -> fuse3::Result<ReplyOpen> {
        let node = self.get_node_or_enoent(inode)?;
        if node.kind.is_dir() {
            return Err(Errno::from(libc::EISDIR));
        }
        let writable = is_write_flags(flags);
        if writable {
            self.check_writable_node(&node)?;
        }

        let mut dirty = false;
        if writable && (flags as i32 & libc::O_TRUNC) != 0 {
            self.cache.truncate(inode, 0).await.map_err(Self::map_err)?;
            self.store
                .update_node_size_mtime(inode, 0, Utc::now().timestamp())
                .map_err(Self::map_err)?;
            dirty = true;
        }

        self.cache.acquire_handle(inode, node.generation).await;
        let fh = self.alloc_fh();
        self.handles.lock().await.insert(
            fh,
            OpenHandle {
                inode,
                generation: node.generation,
                writable,
                dirty,
                base_revision_id: node.revision_id.clone(),
                base_md5: node.md5.clone(),
            },
        );
        Ok(ReplyOpen { fh, flags: 0 })
    }

    async fn read(
        &self,
        _req: Request,
        inode: Inode,
        _fh: u64,
        offset: u64,
        size: u32,
    ) -> fuse3::Result<ReplyData> {
        let node = self.get_node_or_enoent(inode)?;
        if node.kind == NodeKind::GoogleDocStub {
            let stub = render_gdoc_desktop_stub(
                &node.name,
                &node.mime_type,
                node.web_view_link.as_deref(),
                &node.remote_id,
            );
            let start = (offset as usize).min(stub.len());
            let end = start.saturating_add(size as usize).min(stub.len());
            return Ok(ReplyData {
                data: Bytes::copy_from_slice(&stub[start..end]),
            });
        }
        let data = self
            .cache
            .read_at(inode, offset, size)
            .await
            .map_err(Self::map_err)?;
        Ok(ReplyData { data })
    }

    async fn create(
        &self,
        _req: Request,
        parent: Inode,
        name: &OsStr,
        _mode: u32,
        flags: u32,
    ) -> fuse3::Result<ReplyCreated> {
        let parent_node = self.get_node_or_enoent(parent)?;
        if !parent_node.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        self.check_writable_node(&parent_node)?;
        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::EINVAL))?;
        if self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .is_some()
        {
            if (flags as i32 & libc::O_EXCL) != 0 {
                return Err(Errno::from(libc::EEXIST));
            }
            return Err(Errno::from(libc::EEXIST));
        }

        let node = self
            .store
            .create_local_node(
                parent,
                name_str,
                NodeKind::File,
                infer_mime_type(name_str),
            )
            .map_err(Self::map_err)?;
        self.cache
            .ensure_dirty_staging(node.inode, true)
            .await
            .map_err(Self::map_err)?;
        self.cache.acquire_handle(node.inode, node.generation).await;

        let fh = self.alloc_fh();
        self.handles.lock().await.insert(
            fh,
            OpenHandle {
                inode: node.inode,
                generation: node.generation,
                writable: true,
                dirty: true,
                base_revision_id: None,
                base_md5: None,
            },
        );
        Ok(ReplyCreated {
            ttl: DEFAULT_TTL,
            attr: self.file_attr_for(&node),
            generation: node.generation,
            fh,
            flags: 0,
        })
    }

    async fn write(
        &self,
        _req: Request,
        inode: Inode,
        fh: u64,
        offset: u64,
        data: &[u8],
        _write_flags: u32,
        _flags: u32,
    ) -> fuse3::Result<ReplyWrite> {
        let node = self.get_node_or_enoent(inode)?;
        self.check_writable_node(&node)?;
        {
            let map = self.handles.lock().await;
            if let Some(h) = map.get(&fh) {
                if !h.writable {
                    return Err(Errno::from(libc::EBADF));
                }
            }
        }
        let new_len = self
            .cache
            .write_at(inode, offset, data)
            .await
            .map_err(Self::map_err)?;
        self.store
            .update_node_size_mtime(inode, new_len, Utc::now().timestamp())
            .map_err(Self::map_err)?;
        {
            let mut map = self.handles.lock().await;
            if let Some(h) = map.get_mut(&fh) {
                h.dirty = true;
            }
        }
        Ok(ReplyWrite {
            written: data.len() as u32,
        })
    }

    async fn flush(
        &self,
        _req: Request,
        _inode: Inode,
        fh: u64,
        _lock_owner: u64,
    ) -> fuse3::Result<()> {
        self.flush_handle_if_dirty(fh).await
    }

    async fn fsync(
        &self,
        _req: Request,
        _inode: Inode,
        fh: u64,
        _datasync: bool,
    ) -> fuse3::Result<()> {
        self.flush_handle_if_dirty(fh).await
    }

    async fn release(
        &self,
        _req: Request,
        inode: Inode,
        fh: u64,
        _flags: u32,
        _lock_owner: u64,
        _flush: bool,
    ) -> fuse3::Result<()> {
        let _ = self.flush_handle_if_dirty(fh).await;
        let removed = self.handles.lock().await.remove(&fh);
        let gen = removed.map(|h| h.generation).unwrap_or(1);
        self.cache.release_handle(inode, gen).await;
        Ok(())
    }

    async fn mkdir(
        &self,
        _req: Request,
        parent: Inode,
        name: &OsStr,
        _mode: u32,
        _umask: u32,
    ) -> fuse3::Result<ReplyEntry> {
        let parent_node = self.get_node_or_enoent(parent)?;
        if !parent_node.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        self.check_writable_node(&parent_node)?;
        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::EINVAL))?;
        if self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .is_some()
        {
            return Err(Errno::from(libc::EEXIST));
        }

        let node = self
            .store
            .create_local_node(
                parent,
                name_str,
                NodeKind::Folder,
                "application/vnd.google-apps.folder",
            )
            .map_err(Self::map_err)?;
        let payload = json!({
            "parent_inode": parent,
            "name": node.name,
        });
        self.store
            .enqueue_upload(node.inode, UploadOpKind::CreateFolder, &payload.to_string())
            .map_err(Self::map_err)?;
        self.sync_notify.notify_one();

        Ok(ReplyEntry {
            ttl: DEFAULT_TTL,
            attr: self.file_attr_for(&node),
            generation: node.generation,
        })
    }

    async fn unlink(&self, _req: Request, parent: Inode, name: &OsStr) -> fuse3::Result<()> {
        let parent_node = self.get_node_or_enoent(parent)?;
        self.check_writable_node(&parent_node)?;
        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::ENOENT))?;
        let target = self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        if target.kind.is_dir() {
            return Err(Errno::from(libc::EISDIR));
        }
        if target.read_only {
            return Err(Errno::from(libc::EACCES));
        }

        let local_path = self
            .store
            .inode_to_path(target.inode)
            .unwrap_or_else(|_| format!("/{}", target.display_name));
        self.store
            .cancel_uploads_for_inode(target.inode)
            .map_err(Self::map_err)?;
        self.store
            .trash_local_node(target.inode)
            .map_err(Self::map_err)?;
        self.cache.remove_dirty_staging(target.inode, target.generation);
        if !target.is_local_only_id() {
            if self.confirm_deletions.load(Ordering::Relaxed) {
                let del_id = self
                    .store
                    .insert_pending_deletion(
                        target.inode,
                        &target.remote_id,
                        &local_path,
                        target.kind,
                        target.size,
                    )
                    .map_err(Self::map_err)?;
                if let Some(ref cb) = self.on_deletion_pending {
                    if let Ok(Some(rec)) = self.store.get_pending_deletion(del_id) {
                        cb(rec);
                    }
                }
            } else {
                let payload = json!({ "remote_id": target.remote_id });
                self.store
                    .enqueue_upload(target.inode, UploadOpKind::Trash, &payload.to_string())
                    .map_err(Self::map_err)?;
                self.sync_notify.notify_one();
            }
        }
        Ok(())
    }

    async fn rmdir(&self, _req: Request, parent: Inode, name: &OsStr) -> fuse3::Result<()> {
        let parent_node = self.get_node_or_enoent(parent)?;
        self.check_writable_node(&parent_node)?;
        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::ENOENT))?;
        let target = self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        if !target.kind.is_dir() {
            return Err(Errno::from(libc::ENOTDIR));
        }
        if target.kind == NodeKind::VirtualFolder || target.read_only {
            return Err(Errno::from(libc::EACCES));
        }
        if !self
            .store
            .list_children(target.inode)
            .map_err(Self::map_err)?
            .is_empty()
        {
            return Err(Errno::from(libc::ENOTEMPTY));
        }

        let local_path = self
            .store
            .inode_to_path(target.inode)
            .unwrap_or_else(|_| format!("/{}", target.display_name));
        self.store
            .cancel_uploads_for_inode(target.inode)
            .map_err(Self::map_err)?;
        self.store
            .trash_local_node(target.inode)
            .map_err(Self::map_err)?;
        if !target.is_local_only_id() {
            if self.confirm_deletions.load(Ordering::Relaxed) {
                let del_id = self
                    .store
                    .insert_pending_deletion(
                        target.inode,
                        &target.remote_id,
                        &local_path,
                        target.kind,
                        target.size,
                    )
                    .map_err(Self::map_err)?;
                if let Some(ref cb) = self.on_deletion_pending {
                    if let Ok(Some(rec)) = self.store.get_pending_deletion(del_id) {
                        cb(rec);
                    }
                }
            } else {
                let payload = json!({ "remote_id": target.remote_id });
                self.store
                    .enqueue_upload(target.inode, UploadOpKind::Trash, &payload.to_string())
                    .map_err(Self::map_err)?;
                self.sync_notify.notify_one();
            }
        }
        Ok(())
    }

    async fn rename(
        &self,
        _req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
    ) -> fuse3::Result<()> {
        let old_parent_node = self.get_node_or_enoent(parent)?;
        let new_parent_node = self.get_node_or_enoent(new_parent)?;
        self.check_writable_node(&old_parent_node)?;
        self.check_writable_node(&new_parent_node)?;

        let name_str = name.to_str().ok_or_else(|| Errno::from(libc::ENOENT))?;
        let new_name_str = new_name.to_str().ok_or_else(|| Errno::from(libc::EINVAL))?;
        let node = self
            .store
            .lookup_child(parent, name_str)
            .map_err(Self::map_err)?
            .ok_or_else(|| Errno::from(libc::ENOENT))?;
        if node.read_only || node.kind == NodeKind::VirtualFolder {
            return Err(Errno::from(libc::EACCES));
        }

        // Handle POSIX atomic replace if target exists.
        if let Some(existing) = self
            .store
            .lookup_child(new_parent, new_name_str)
            .map_err(Self::map_err)?
        {
            if existing.inode != node.inode {
                if existing.read_only || existing.kind == NodeKind::VirtualFolder {
                    return Err(Errno::from(libc::EACCES));
                }
                if existing.kind.is_dir()
                    && !self
                        .store
                        .list_children(existing.inode)
                        .map_err(Self::map_err)?
                        .is_empty()
                {
                    return Err(Errno::from(libc::ENOTEMPTY));
                }

                // Editor atomic-save: local temp file renamed over a synced remote file
                // adopts the remote file ID so sharing links & revision history stay intact.
                if node.is_local_only_id()
                    && node.kind == NodeKind::File
                    && !existing.is_local_only_id()
                    && existing.kind == NodeKind::File
                {
                    self.store
                        .cancel_uploads_for_inode(existing.inode)
                        .map_err(Self::map_err)?;
                    self.store
                        .cancel_uploads_for_inode(node.inode)
                        .map_err(Self::map_err)?;
                    let (adopted, base_rev, base_md5) = self
                        .store
                        .adopt_remote_identity_on_atomic_replace(
                            node.inode,
                            existing.inode,
                            new_parent,
                            new_name_str,
                        )
                        .map_err(Self::map_err)?;

                    let mut has_open_writable = false;
                    {
                        let mut map = self.handles.lock().await;
                        for h in map.values_mut() {
                            if h.inode == adopted.inode {
                                h.base_revision_id = base_rev.clone();
                                h.base_md5 = base_md5.clone();
                                if h.writable {
                                    has_open_writable = true;
                                }
                            }
                        }
                    }

                    if !has_open_writable {
                        let (size, md5_hex, staging_path) = self
                            .cache
                            .finalize_dirty(adopted.inode)
                            .map_err(Self::map_err)?;
                        let ts = adopted.mtime;
                        self.store
                            .mark_dirty(adopted.inode, size, ts, Some(&md5_hex))
                            .map_err(Self::map_err)?;
                        let payload = json!({
                            "remote_id": adopted.remote_id,
                            "name": adopted.name,
                            "mime_type": adopted.mime_type,
                            "total_size": size,
                            "staging_path": staging_path.to_string_lossy(),
                            "local_md5": md5_hex,
                            "mtime": ts,
                            "base_revision_id": base_rev,
                            "base_md5": base_md5,
                        });
                        self.store
                            .enqueue_upload(
                                adopted.inode,
                                UploadOpKind::UpdateContent,
                                &payload.to_string(),
                            )
                            .map_err(Self::map_err)?;
                        self.sync_notify.notify_one();
                    }
                    return Ok(());
                }

                self.store
                    .cancel_uploads_for_inode(existing.inode)
                    .map_err(Self::map_err)?;
                self.store
                    .trash_local_node(existing.inode)
                    .map_err(Self::map_err)?;
                if !existing.is_local_only_id() {
                    let payload = json!({ "remote_id": existing.remote_id });
                    self.store
                        .enqueue_upload(existing.inode, UploadOpKind::Trash, &payload.to_string())
                        .map_err(Self::map_err)?;
                }
            }
        }

        self.store
            .rename_local_node(node.inode, new_parent, new_name_str)
            .map_err(Self::map_err)?;

        if !node.is_local_only_id() {
            let payload = json!({
                "remote_id": node.remote_id,
                "new_name": new_name_str,
                "old_parent_inode": parent,
                "new_parent_inode": new_parent,
            });
            self.store
                .enqueue_upload(node.inode, UploadOpKind::RenameMove, &payload.to_string())
                .map_err(Self::map_err)?;
            self.sync_notify.notify_one();
        } else if node.kind == NodeKind::File {
            let has_open_writable = self
                .handles
                .lock()
                .await
                .values()
                .any(|h| h.inode == node.inode && h.writable);
            if !has_open_writable {
                let updated = self.get_node_or_enoent(node.inode)?;
                let staging = self
                    .cache
                    .dirty_staging_path(updated.inode, updated.generation);
                if staging.exists() {
                    let (size, md5_hex, staging_path) = self
                        .cache
                        .finalize_dirty(updated.inode)
                        .map_err(Self::map_err)?;
                    self.store
                        .cancel_content_uploads_for_inode(updated.inode)
                        .map_err(Self::map_err)?;
                    let payload = json!({
                        "parent_inode": new_parent,
                        "name": updated.name,
                        "mime_type": updated.mime_type,
                        "total_size": size,
                        "staging_path": staging_path.to_string_lossy(),
                        "local_md5": md5_hex,
                        "mtime": updated.mtime,
                    });
                    self.store
                        .enqueue_upload(
                            updated.inode,
                            UploadOpKind::CreateFile,
                            &payload.to_string(),
                        )
                        .map_err(Self::map_err)?;
                    self.sync_notify.notify_one();
                }
            }
        }
        Ok(())
    }

    async fn rename2(
        &self,
        req: Request,
        parent: Inode,
        name: &OsStr,
        new_parent: Inode,
        new_name: &OsStr,
        flags: u32,
    ) -> fuse3::Result<()> {
        if flags != 0 {
            return Err(Errno::from(libc::EINVAL));
        }
        self.rename(req, parent, name, new_parent, new_name).await
    }

    async fn statfs(&self, _req: Request, _inode: Inode) -> fuse3::Result<ReplyStatFs> {
        let meta = self.store.sync_meta().map_err(Self::map_err)?;
        let bsize = 4096u64;
        let total_bytes = meta
            .as_ref()
            .and_then(|m| m.quota_limit)
            .unwrap_or(100 * 1024 * 1024 * 1024);
        let used_bytes = meta.as_ref().map(|m| m.quota_usage).unwrap_or(0);
        let blocks = total_bytes / bsize;
        let free_blocks = total_bytes.saturating_sub(used_bytes) / bsize;
        let files = self.store.total_node_count().unwrap_or(0);
        Ok(ReplyStatFs {
            blocks,
            bfree: free_blocks,
            bavail: free_blocks,
            files,
            ffree: 1_000_000,
            bsize: bsize as u32,
            namelen: 255,
            frsize: bsize as u32,
        })
    }

    async fn getxattr(
        &self,
        _req: Request,
        inode: Inode,
        name: &OsStr,
        size: u32,
    ) -> fuse3::Result<ReplyXAttr> {
        let node = self.get_node_or_enoent(inode)?;
        let value = match name.to_str() {
            Some("user.driveway.state") => node.local_state.as_str().as_bytes().to_vec(),
            Some("user.driveway.remote_id") => node.remote_id.into_bytes(),
            Some("user.driveway.pinned") => {
                (if node.pinned { "true" } else { "false" }).as_bytes().to_vec()
            }
            Some("user.driveway.web_link") => {
                drive_web_url(node.kind, &node.remote_id, node.web_view_link.as_deref())
                    .ok_or_else(|| Errno::from(libc::ENODATA))?
                    .into_bytes()
            }
            _ => return Err(Errno::from(libc::ENODATA)),
        };
        if size == 0 {
            return Ok(ReplyXAttr::Size(value.len() as u32));
        }
        if (size as usize) < value.len() {
            return Err(Errno::from(libc::ERANGE));
        }
        Ok(ReplyXAttr::Data(Bytes::from(value)))
    }

    async fn listxattr(&self, _req: Request, inode: Inode, size: u32) -> fuse3::Result<ReplyXAttr> {
        let node = self.get_node_or_enoent(inode)?;
        let mut names = Vec::new();
        names.extend_from_slice(b"user.driveway.state\0");
        names.extend_from_slice(b"user.driveway.remote_id\0");
        names.extend_from_slice(b"user.driveway.pinned\0");
        if drive_web_url(node.kind, &node.remote_id, node.web_view_link.as_deref()).is_some() {
            names.extend_from_slice(b"user.driveway.web_link\0");
        }
        if size == 0 {
            return Ok(ReplyXAttr::Size(names.len() as u32));
        }
        if (size as usize) < names.len() {
            return Err(Errno::from(libc::ERANGE));
        }
        Ok(ReplyXAttr::Data(Bytes::from(names)))
    }
}
