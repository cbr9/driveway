use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use nfsserve::nfs::{
    fattr3, fileid3, filename3, ftype3, nfspath3, nfsstat3, nfstime3, sattr3, set_size3, specdata3,
};
use nfsserve::tcp::{NFSTcp, NFSTcpListener};
use nfsserve::vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities};
use serde_json::json;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use drivevfs_cache::BlockCache;
use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::gdoc::render_native_gdoc_stub;
use drivevfs_core::model::{NodeKind, ROOT_INODE};
use drivevfs_store::{NodeRow, Store, UploadOpKind};

use crate::util::relative_path;

type DirtyBaseMap = HashMap<u64, (Option<String>, Option<String>)>;

const DEFAULT_NFS_LIVE_DEBOUNCE_SECS: i64 = 2;

#[derive(Clone)]
pub struct DriveNfs {
    store: Store,
    cache: Arc<BlockCache>,
    sync_notify: Arc<Notify>,
    read_only: bool,
    uid: u32,
    gid: u32,
    write_debounce_secs: Arc<AtomicI64>,
    dirty_bases: Arc<Mutex<DirtyBaseMap>>,
}

impl DriveNfs {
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
            write_debounce_secs: Arc::new(AtomicI64::new(0)),
            dirty_bases: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_write_debounce_secs(self, secs: i64) -> Self {
        self.set_write_debounce_secs(secs);
        self
    }

    pub fn set_write_debounce_secs(&self, secs: i64) {
        self.write_debounce_secs
            .store(secs.max(0), Ordering::Relaxed);
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn cache(&self) -> &Arc<BlockCache> {
        &self.cache
    }

    pub fn sync_notify(&self) -> &Arc<Notify> {
        &self.sync_notify
    }

    fn map_err(e: CoreError) -> nfsstat3 {
        match e {
            CoreError::NotFound(_) => nfsstat3::NFS3ERR_NOENT,
            CoreError::PermissionDenied(_) => nfsstat3::NFS3ERR_ACCES,
            _ => nfsstat3::NFS3ERR_IO,
        }
    }

    fn get_node_or_noent(&self, inode: u64) -> Result<NodeRow, nfsstat3> {
        self.store
            .get_node(inode)
            .map_err(Self::map_err)?
            .ok_or(nfsstat3::NFS3ERR_NOENT)
    }

    fn check_writable_node(&self, node: &NodeRow) -> Result<(), nfsstat3> {
        if self.read_only {
            return Err(nfsstat3::NFS3ERR_ROFS);
        }
        if node.read_only
            || matches!(
                node.kind,
                NodeKind::VirtualFolder | NodeKind::GoogleDocStub | NodeKind::Shortcut
            )
        {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        Ok(())
    }

    fn decode_name(name: &filename3, err: nfsstat3) -> Result<&str, nfsstat3> {
        std::str::from_utf8(name.as_ref()).map_err(|_| err)
    }

    fn notify_upload(&self, delay_secs: i64) {
        if delay_secs <= 0 {
            self.sync_notify.notify_one();
            return;
        }
        let notify = self.sync_notify.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(delay_secs as u64)).await;
            notify.notify_one();
        });
    }

    async fn finalize_and_enqueue_content(
        &self,
        node: &NodeRow,
        base_rev: Option<String>,
        base_md5: Option<String>,
    ) -> Result<(), nfsstat3> {
        let (size, md5_hex, staging_path) = self
            .cache
            .finalize_dirty(node.inode)
            .map_err(Self::map_err)?;
        let now = Utc::now().timestamp();
        self.store
            .mark_dirty(node.inode, size, now, Some(&md5_hex))
            .map_err(Self::map_err)?;
        self.store
            .cancel_content_uploads_for_inode(node.inode)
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
                    "base_revision_id": base_rev.or_else(|| node.revision_id.clone()),
                    "base_md5": base_md5,
                }),
            )
        };

        let delay = self.write_debounce_secs.load(Ordering::Relaxed);
        self.store
            .enqueue_upload_delayed(node.inode, op_kind, &payload.to_string(), delay)
            .map_err(Self::map_err)?;
        self.notify_upload(delay);
        Ok(())
    }

    async fn capture_dirty_base(&self, node: &NodeRow) -> (Option<String>, Option<String>) {
        let mut bases = self.dirty_bases.lock().await;
        if !node.dirty {
            let entry = (node.revision_id.clone(), node.md5.clone());
            bases.insert(node.inode, entry.clone());
            return entry;
        }
        bases
            .entry(node.inode)
            .or_insert_with(|| (node.revision_id.clone(), node.md5.clone()))
            .clone()
    }

    fn compute_shortcut_target(&self, node: &NodeRow) -> Result<String, nfsstat3> {
        let target_remote = node
            .target_remote_id
            .as_deref()
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        let target_node = self
            .store
            .get_node_by_remote_id(target_remote)
            .map_err(Self::map_err)?
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        let target_path = self
            .store
            .inode_to_path(target_node.inode)
            .map_err(Self::map_err)?;
        let parent_path = if let Some(pi) = node.parent_inode {
            self.store.inode_to_path(pi).map_err(Self::map_err)?
        } else {
            "/".to_string()
        };
        Ok(relative_path(&parent_path, &target_path))
    }
}

pub fn node_to_fattr3(node: &NodeRow, uid: u32, gid: u32) -> fattr3 {
    let (ftype, mode, size, nlink) = match node.kind {
        NodeKind::Folder => {
            let mode = if node.read_only { 0o555 } else { 0o755 };
            (ftype3::NF3DIR, mode, 0, 2)
        }
        NodeKind::VirtualFolder => (ftype3::NF3DIR, 0o555, 0, 2),
        NodeKind::File => {
            let mode = if node.read_only { 0o444 } else { 0o644 };
            (ftype3::NF3REG, mode, node.size, 1)
        }
        NodeKind::GoogleDocStub => {
            let sz = render_native_gdoc_stub(
                &node.name,
                &node.mime_type,
                node.web_view_link.as_deref(),
                &node.remote_id,
            )
            .len() as u64;
            (ftype3::NF3REG, 0o444, sz, 1)
        }
        NodeKind::Shortcut => (ftype3::NF3LNK, 0o777, 64, 1),
    };

    let ts = |secs: i64| nfstime3 {
        seconds: secs.max(0) as u32,
        nseconds: 0,
    };

    fattr3 {
        ftype,
        mode,
        nlink,
        uid,
        gid,
        size,
        used: size,
        rdev: specdata3::default(),
        fsid: 1,
        fileid: node.inode,
        atime: ts(node.last_accessed_at.max(node.mtime)),
        mtime: ts(node.mtime),
        ctime: ts(node.ctime),
    }
}

#[async_trait]
impl NFSFileSystem for DriveNfs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.read_only {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    fn root_dir(&self) -> fileid3 {
        ROOT_INODE
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let name = Self::decode_name(filename, nfsstat3::NFS3ERR_NOENT)?;
        if name == "." {
            return Ok(dirid);
        }
        if name == ".." {
            let dir = self.get_node_or_noent(dirid)?;
            return Ok(dir.parent_inode.unwrap_or(ROOT_INODE));
        }
        let child = self
            .store
            .lookup_child(dirid, name)
            .map_err(Self::map_err)?
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        Ok(child.inode)
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let node = self.get_node_or_noent(id)?;
        Ok(node_to_fattr3(&node, self.uid, self.gid))
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let node = self.get_node_or_noent(id)?;
        if let set_size3::size(new_size) = setattr.size {
            self.check_writable_node(&node)?;
            let (base_rev, base_md5) = self.capture_dirty_base(&node).await;
            let now = Utc::now().timestamp();
            self.cache
                .truncate(id, new_size)
                .await
                .map_err(Self::map_err)?;
            self.store
                .update_node_size_mtime(id, new_size, now)
                .map_err(Self::map_err)?;
            self.finalize_and_enqueue_content(&node, base_rev, base_md5)
                .await?;
        }
        let updated = self.get_node_or_noent(id)?;
        Ok(node_to_fattr3(&updated, self.uid, self.gid))
    }

    async fn read(&self, id: fileid3, offset: u64, count: u32) -> Result<(Vec<u8>, bool), nfsstat3> {
        let node = self.get_node_or_noent(id)?;
        if node.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_ISDIR);
        }
        if node.kind == NodeKind::GoogleDocStub {
            let stub = render_native_gdoc_stub(
                &node.name,
                &node.mime_type,
                node.web_view_link.as_deref(),
                &node.remote_id,
            );
            let start = (offset as usize).min(stub.len());
            let end = start.saturating_add(count as usize).min(stub.len());
            let eof = end >= stub.len();
            return Ok((stub[start..end].to_vec(), eof));
        }
        let data = self
            .cache
            .read_at(id, offset, count)
            .await
            .map_err(Self::map_err)?;
        let eof = offset.saturating_add(data.len() as u64) >= node.size;
        Ok((data.to_vec(), eof))
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let node = self.get_node_or_noent(id)?;
        self.check_writable_node(&node)?;
        if node.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_ISDIR);
        }

        let (base_rev, base_md5) = self.capture_dirty_base(&node).await;
        let new_len = self
            .cache
            .write_at(id, offset, data)
            .await
            .map_err(Self::map_err)?;
        self.store
            .update_node_size_mtime(id, new_len, Utc::now().timestamp())
            .map_err(Self::map_err)?;
        self.finalize_and_enqueue_content(&node, base_rev, base_md5)
            .await?;

        let updated = self.get_node_or_noent(id)?;
        Ok(node_to_fattr3(&updated, self.uid, self.gid))
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let parent = self.get_node_or_noent(dirid)?;
        if !parent.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        self.check_writable_node(&parent)?;
        let name = Self::decode_name(filename, nfsstat3::NFS3ERR_INVAL)?;

        if let Some(existing) = self
            .store
            .lookup_child(dirid, name)
            .map_err(Self::map_err)?
        {
            self.check_writable_node(&existing)?;
            if let set_size3::size(new_size) = attr.size {
                let (base_rev, base_md5) = self.capture_dirty_base(&existing).await;
                self.cache
                    .truncate(existing.inode, new_size)
                    .await
                    .map_err(Self::map_err)?;
                self.store
                    .update_node_size_mtime(existing.inode, new_size, Utc::now().timestamp())
                    .map_err(Self::map_err)?;
                self.finalize_and_enqueue_content(&existing, base_rev, base_md5)
                    .await?;
            }
            let updated = self.get_node_or_noent(existing.inode)?;
            return Ok((updated.inode, node_to_fattr3(&updated, self.uid, self.gid)));
        }

        let node = self
            .store
            .create_local_node(dirid, name, NodeKind::File, "application/octet-stream")
            .map_err(Self::map_err)?;
        self.cache
            .ensure_dirty_staging(node.inode, true)
            .await
            .map_err(Self::map_err)?;
        if let set_size3::size(new_size) = attr.size {
            if new_size > 0 {
                self.cache
                    .truncate(node.inode, new_size)
                    .await
                    .map_err(Self::map_err)?;
                self.store
                    .update_node_size_mtime(node.inode, new_size, Utc::now().timestamp())
                    .map_err(Self::map_err)?;
            }
        }
        let updated = self.get_node_or_noent(node.inode)?;
        self.finalize_and_enqueue_content(&updated, None, None)
            .await?;
        let updated = self.get_node_or_noent(node.inode)?;
        Ok((updated.inode, node_to_fattr3(&updated, self.uid, self.gid)))
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        let parent = self.get_node_or_noent(dirid)?;
        if !parent.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        self.check_writable_node(&parent)?;
        let name = Self::decode_name(filename, nfsstat3::NFS3ERR_INVAL)?;
        if self
            .store
            .lookup_child(dirid, name)
            .map_err(Self::map_err)?
            .is_some()
        {
            return Err(nfsstat3::NFS3ERR_EXIST);
        }
        let node = self
            .store
            .create_local_node(dirid, name, NodeKind::File, "application/octet-stream")
            .map_err(Self::map_err)?;
        self.cache
            .ensure_dirty_staging(node.inode, true)
            .await
            .map_err(Self::map_err)?;
        self.finalize_and_enqueue_content(&node, None, None)
            .await?;
        Ok(node.inode)
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let parent = self.get_node_or_noent(dirid)?;
        if !parent.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        self.check_writable_node(&parent)?;
        let name = Self::decode_name(dirname, nfsstat3::NFS3ERR_INVAL)?;
        if self
            .store
            .lookup_child(dirid, name)
            .map_err(Self::map_err)?
            .is_some()
        {
            return Err(nfsstat3::NFS3ERR_EXIST);
        }

        let node = self
            .store
            .create_local_node(
                dirid,
                name,
                NodeKind::Folder,
                "application/vnd.google-apps.folder",
            )
            .map_err(Self::map_err)?;
        let payload = json!({
            "parent_inode": dirid,
            "name": node.name,
        });
        self.store
            .enqueue_upload(node.inode, UploadOpKind::CreateFolder, &payload.to_string())
            .map_err(Self::map_err)?;
        self.sync_notify.notify_one();

        Ok((node.inode, node_to_fattr3(&node, self.uid, self.gid)))
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        let parent = self.get_node_or_noent(dirid)?;
        self.check_writable_node(&parent)?;
        let name = Self::decode_name(filename, nfsstat3::NFS3ERR_NOENT)?;
        let target = self
            .store
            .lookup_child(dirid, name)
            .map_err(Self::map_err)?
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        if target.kind == NodeKind::VirtualFolder || target.read_only {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        if target.kind.is_dir()
            && !self
                .store
                .list_children(target.inode)
                .map_err(Self::map_err)?
                .is_empty()
        {
            return Err(nfsstat3::NFS3ERR_NOTEMPTY);
        }

        self.store
            .cancel_uploads_for_inode(target.inode)
            .map_err(Self::map_err)?;
        self.store
            .trash_local_node(target.inode)
            .map_err(Self::map_err)?;
        if !target.kind.is_dir() {
            self.cache
                .remove_dirty_staging(target.inode, target.generation);
        }
        self.dirty_bases.lock().await.remove(&target.inode);
        if !target.is_local_only_id() {
            let payload = json!({ "remote_id": target.remote_id });
            self.store
                .enqueue_upload(target.inode, UploadOpKind::Trash, &payload.to_string())
                .map_err(Self::map_err)?;
            self.sync_notify.notify_one();
        }
        Ok(())
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        let old_parent = self.get_node_or_noent(from_dirid)?;
        let new_parent = self.get_node_or_noent(to_dirid)?;
        self.check_writable_node(&old_parent)?;
        self.check_writable_node(&new_parent)?;

        let old_name = Self::decode_name(from_filename, nfsstat3::NFS3ERR_NOENT)?;
        let new_name = Self::decode_name(to_filename, nfsstat3::NFS3ERR_INVAL)?;
        let node = self
            .store
            .lookup_child(from_dirid, old_name)
            .map_err(Self::map_err)?
            .ok_or(nfsstat3::NFS3ERR_NOENT)?;
        if node.read_only || node.kind == NodeKind::VirtualFolder {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }

        if let Some(existing) = self
            .store
            .lookup_child(to_dirid, new_name)
            .map_err(Self::map_err)?
        {
            if existing.inode != node.inode {
                if existing.kind.is_dir()
                    && !self
                        .store
                        .list_children(existing.inode)
                        .map_err(Self::map_err)?
                        .is_empty()
                {
                    return Err(nfsstat3::NFS3ERR_NOTEMPTY);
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
            .rename_local_node(node.inode, to_dirid, new_name)
            .map_err(Self::map_err)?;

        if !node.is_local_only_id() {
            let payload = json!({
                "remote_id": node.remote_id,
                "new_name": new_name,
                "old_parent_inode": from_dirid,
                "new_parent_inode": to_dirid,
            });
            self.store
                .enqueue_upload(node.inode, UploadOpKind::RenameMove, &payload.to_string())
                .map_err(Self::map_err)?;
            self.sync_notify.notify_one();
        }
        Ok(())
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let dir = self.get_node_or_noent(dirid)?;
        if !dir.kind.is_dir() {
            return Err(nfsstat3::NFS3ERR_NOTDIR);
        }
        let children = self.store.list_children(dirid).map_err(Self::map_err)?;
        let start_idx = if start_after == 0 {
            0
        } else {
            children
                .iter()
                .position(|c| c.inode == start_after)
                .map(|i| i + 1)
                .unwrap_or(children.len())
        };

        let remaining = &children[start_idx..];
        let take_count = max_entries.min(remaining.len());
        let entries = remaining[..take_count]
            .iter()
            .map(|c| DirEntry {
                fileid: c.inode,
                name: filename3::from(c.display_name.as_bytes()),
                attr: node_to_fattr3(c, self.uid, self.gid),
            })
            .collect();
        let end = start_idx + take_count >= children.len();
        Ok(ReadDirResult { entries, end })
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

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        let node = self.get_node_or_noent(id)?;
        if node.kind != NodeKind::Shortcut {
            return Err(nfsstat3::NFS3ERR_INVAL);
        }
        let target = self.compute_shortcut_target(&node)?;
        Ok(nfspath3::from(target.into_bytes()))
    }
}

pub struct NfsServerHandle {
    port: u16,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl NfsServerHandle {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub async fn shutdown(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

pub async fn start_nfs_server(fs: DriveNfs, port: u16) -> CoreResult<NfsServerHandle> {
    let listener = NFSTcpListener::bind(&format!("127.0.0.1:{port}"), fs)
        .await
        .map_err(CoreError::Io)?;
    let bound_port = listener.get_listen_port();
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        tokio::select! {
            res = listener.handle_forever() => {
                if let Err(e) = res {
                    warn!(error = %e, "NFS loopback server stopped with error");
                }
            }
            _ = task_cancel.cancelled() => {}
        }
    });
    Ok(NfsServerHandle {
        port: bound_port,
        cancel,
        task,
    })
}

pub struct NfsMountHandle {
    mount_point: PathBuf,
    server: NfsServerHandle,
}

impl NfsMountHandle {
    pub fn port(&self) -> u16 {
        self.server.port()
    }

    pub fn mount_point(&self) -> &Path {
        &self.mount_point
    }

    pub async fn unmount(self) -> CoreResult<()> {
        let unmount_result = run_unmount(&self.mount_point);
        self.server.shutdown().await;
        unmount_result
    }
}

fn run_unmount(mount_point: &Path) -> CoreResult<()> {
    let status = Command::new("umount")
        .arg(mount_point)
        .status()
        .map_err(CoreError::Io)?;
    if status.success() {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let fallback = Command::new("diskutil")
            .args(["unmount", "force"])
            .arg(mount_point)
            .status()
            .map_err(CoreError::Io)?;
        if fallback.success() {
            return Ok(());
        }
        return Err(CoreError::Other(format!(
            "failed to unmount {:?} (umount: {status}, diskutil: {fallback})",
            mount_point
        )));
    }

    #[cfg(not(target_os = "macos"))]
    {
        Err(CoreError::Other(format!(
            "failed to unmount {:?} (umount exit status: {status})",
            mount_point
        )))
    }
}

pub async fn mount_nfs_loopback(
    fs: DriveNfs,
    mount_point: &Path,
    read_only: bool,
) -> CoreResult<NfsMountHandle> {
    std::fs::create_dir_all(mount_point)?;
    fs.set_write_debounce_secs(DEFAULT_NFS_LIVE_DEBOUNCE_SECS);
    let server = start_nfs_server(fs, 0).await?;
    let port = server.port();

    let mount_res = invoke_mount_nfs(port, mount_point, read_only);
    if let Err(err) = mount_res {
        server.shutdown().await;
        return Err(err);
    }

    info!(port, mount_point = ?mount_point, read_only, "mounted loopback NFSv3 filesystem");
    Ok(NfsMountHandle {
        mount_point: mount_point.to_path_buf(),
        server,
    })
}

fn invoke_mount_nfs(port: u16, mount_point: &Path, read_only: bool) -> CoreResult<()> {
    #[cfg(target_os = "macos")]
    {
        let mut opts = format!(
            "nolocks,vers=3,tcp,soft,intr,rsize=131072,wsize=131072,port={port},mountport={port},noresvport"
        );
        if read_only {
            opts.push_str(",rdonly");
        }
        let status = Command::new("/sbin/mount_nfs")
            .args(["-o", &opts, "127.0.0.1:/"])
            .arg(mount_point)
            .status()
            .map_err(CoreError::Io)?;
        if status.success() {
            Ok(())
        } else {
            Err(CoreError::Other(format!(
                "/sbin/mount_nfs failed for {:?} with status {status}",
                mount_point
            )))
        }
    }

    #[cfg(target_os = "linux")]
    {
        let mut opts = format!(
            "nolock,vers=3,tcp,soft,intr,rsize=131072,wsize=131072,port={port},mountport={port}"
        );
        if read_only {
            opts.push_str(",ro");
        }
        let status = Command::new("mount")
            .args(["-t", "nfs", "-o", &opts, "127.0.0.1:/"])
            .arg(mount_point)
            .status()
            .map_err(CoreError::Io)?;
        if status.success() {
            Ok(())
        } else {
            Err(CoreError::Other(format!(
                "mount -t nfs failed for {:?} with status {status}",
                mount_point
            )))
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (port, mount_point, read_only);
        Err(CoreError::Other(
            "loopback NFSv3 mounting is only implemented on macOS and Linux".into(),
        ))
    }
}
