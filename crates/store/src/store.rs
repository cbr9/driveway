use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use driveway_core::disambiguate::{disambiguate_siblings, sanitize_name, SiblingEntry};
use driveway_core::error::{CoreError, CoreResult};
use driveway_core::gdoc::render_gdoc_desktop_stub;
use driveway_core::model::{
    ConflictRecord, ConflictStatus, LocalState, NodeKind, PendingDeletionRecord,
    PendingDeletionStatus, RemoteNode, SharedDrive, FIRST_DYNAMIC_INODE, ROOT_INODE,
    SHARED_DRIVES_DIR_NAME, SHARED_DRIVES_REMOTE_ID, SHARED_DRIVES_ROOT_INODE,
    SHARED_WITH_ME_DIR_NAME, SHARED_WITH_ME_INODE, SHARED_WITH_ME_REMOTE_ID,
};

use crate::migrations::{db_err, migrate};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRow {
    pub inode: u64,
    pub remote_id: String,
    pub parent_remote_id: Option<String>,
    pub parent_inode: Option<u64>,
    pub drive_id: Option<String>,
    pub name: String,
    pub display_name: String,
    pub kind: NodeKind,
    pub mime_type: String,
    pub size: u64,
    pub mtime: i64,
    pub ctime: i64,
    pub created_at: i64,
    pub md5: Option<String>,
    pub revision_id: Option<String>,
    pub generation: u64,
    pub trashed: bool,
    pub read_only: bool,
    pub target_remote_id: Option<String>,
    pub web_view_link: Option<String>,
    pub shared_with_me: bool,
    pub local_state: LocalState,
    pub pinned: bool,
    pub dirty: bool,
    pub last_accessed_at: i64,
}

impl NodeRow {
    pub fn is_local_only_id(&self) -> bool {
        self.remote_id.starts_with("local:")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMetaRow {
    pub account_id: String,
    pub email: String,
    pub root_remote_id: String,
    pub start_page_token: Option<String>,
    pub last_full_sync_at: Option<i64>,
    pub last_poll_at: Option<i64>,
    pub quota_limit: Option<u64>,
    pub quota_usage: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheChunkRow {
    pub inode: u64,
    pub generation: u64,
    pub chunk_index: u64,
    pub size: u64,
    pub last_accessed_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFileRow {
    pub backup_id: String,
    pub rel_path: String,
    pub inode: u64,
    pub size: u64,
    pub mtime: i64,
    pub md5: String,
    pub last_seen_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStats {
    pub total_bytes: u64,
    pub chunk_count: u64,
    pub pinned_bytes: u64,
    pub dirty_bytes: u64,
    pub evictable_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadOpKind {
    CreateFolder,
    CreateFile,
    UpdateContent,
    UpdateMetadata,
    RenameMove,
    Trash,
}

impl UploadOpKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::CreateFolder => "create_folder",
            Self::CreateFile => "create_file",
            Self::UpdateContent => "update_content",
            Self::UpdateMetadata => "update_metadata",
            Self::RenameMove => "rename_move",
            Self::Trash => "trash",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "create_folder" => Self::CreateFolder,
            "create_file" => Self::CreateFile,
            "update_content" => Self::UpdateContent,
            "update_metadata" => Self::UpdateMetadata,
            "rename_move" => Self::RenameMove,
            "trash" => Self::Trash,
            _ => Self::UpdateContent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadJob {
    pub id: i64,
    pub inode: u64,
    pub op_kind: UploadOpKind,
    pub payload_json: String,
    pub upload_uri: Option<String>,
    pub uploaded_bytes: u64,
    pub attempts: u32,
    pub next_retry_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictCandidate {
    pub inode: u64,
    pub remote_id: String,
    pub local_path: String,
    pub local_md5: Option<String>,
    pub remote_md5: Option<String>,
    pub base_revision_id: Option<String>,
    pub remote_revision_id: Option<String>,
    pub remote_node: RemoteNode,
}

#[derive(Debug, Clone, Default)]
pub struct UpsertReport {
    pub upserted_count: usize,
    pub generation_bumped_inodes: Vec<(u64, u64)>, // (inode, new_generation)
    pub updated_pinned_inodes: Vec<u64>,
    pub conflicts: Vec<ConflictCandidate>,
    pub invalidated_entries: Vec<(u64, String)>, // (parent_inode, display_name)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedNodeInfo {
    pub inode: u64,
    pub parent_inode: Option<u64>,
    pub display_name: String,
}

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

impl Store {
    pub fn open(path: &Path) -> CoreResult<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> CoreResult<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("store mutex poisoned")
    }

    pub fn init_roots(
        &self,
        account_id: &str,
        email: &str,
        root_remote_id: &str,
        include_shared_with_me: bool,
        include_shared_drives: bool,
    ) -> CoreResult<()> {
        let now = Utc::now().timestamp();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        tx.execute(
            "INSERT INTO sync_meta (id, account_id, email, root_remote_id, next_inode)
             VALUES (1, ?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET
               account_id = excluded.account_id,
               email = excluded.email,
               root_remote_id = excluded.root_remote_id",
            params![account_id, email, root_remote_id, FIRST_DYNAMIC_INODE as i64],
        )
        .map_err(db_err)?;

        tx.execute(
            "INSERT INTO nodes (
                inode, remote_id, parent_remote_id, parent_inode, name, display_name,
                kind, mime_type, size, mtime, ctime, created_at, trashed, read_only, local_state
            ) VALUES (?1, ?2, NULL, NULL, 'My Drive', 'My Drive', 'folder',
                      'application/vnd.google-apps.folder', 0, ?3, ?3, ?3, 0, 0, 'cloud_only')
            ON CONFLICT(inode) DO UPDATE SET remote_id = excluded.remote_id",
            params![ROOT_INODE as i64, root_remote_id, now],
        )
        .map_err(db_err)?;

        if include_shared_with_me {
            tx.execute(
                "INSERT INTO nodes (
                    inode, remote_id, parent_remote_id, parent_inode, name, display_name,
                    kind, mime_type, size, mtime, ctime, created_at, trashed, read_only, local_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'virtual_folder',
                          'application/vnd.google-apps.folder', 0, ?6, ?6, ?6, 0, 1, 'cloud_only')
                ON CONFLICT(inode) DO UPDATE SET trashed = 0, parent_remote_id = excluded.parent_remote_id, parent_inode = excluded.parent_inode",
                params![
                    SHARED_WITH_ME_INODE as i64,
                    SHARED_WITH_ME_REMOTE_ID,
                    root_remote_id,
                    ROOT_INODE as i64,
                    SHARED_WITH_ME_DIR_NAME,
                    now
                ],
            )
            .map_err(db_err)?;
        }

        if include_shared_drives {
            tx.execute(
                "INSERT INTO nodes (
                    inode, remote_id, parent_remote_id, parent_inode, name, display_name,
                    kind, mime_type, size, mtime, ctime, created_at, trashed, read_only, local_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'virtual_folder',
                          'application/vnd.google-apps.folder', 0, ?6, ?6, ?6, 0, 1, 'cloud_only')
                ON CONFLICT(inode) DO UPDATE SET trashed = 0, parent_remote_id = excluded.parent_remote_id, parent_inode = excluded.parent_inode",
                params![
                    SHARED_DRIVES_ROOT_INODE as i64,
                    SHARED_DRIVES_REMOTE_ID,
                    root_remote_id,
                    ROOT_INODE as i64,
                    SHARED_DRIVES_DIR_NAME,
                    now
                ],
            )
            .map_err(db_err)?;
        }

        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn sync_meta(&self) -> CoreResult<Option<SyncMetaRow>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT account_id, email, root_remote_id, start_page_token, last_full_sync_at,
                    last_poll_at, quota_limit, quota_usage
             FROM sync_meta WHERE id = 1",
            [],
            |r| {
                Ok(SyncMetaRow {
                    account_id: r.get(0)?,
                    email: r.get(1)?,
                    root_remote_id: r.get(2)?,
                    start_page_token: r.get(3)?,
                    last_full_sync_at: r.get(4)?,
                    last_poll_at: r.get(5)?,
                    quota_limit: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
                    quota_usage: r.get::<_, i64>(7)? as u64,
                })
            },
        )
        .optional()
        .map_err(db_err)
    }

    pub fn set_quota(&self, quota_limit: Option<u64>, quota_usage: u64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sync_meta SET quota_limit = ?1, quota_usage = ?2 WHERE id = 1",
            params![quota_limit.map(|v| v as i64), quota_usage as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn set_start_page_token(&self, token: &str) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sync_meta SET start_page_token = ?1 WHERE id = 1",
            params![token],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn mark_full_sync_complete(&self, now: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE sync_meta SET last_full_sync_at = ?1, last_poll_at = ?1 WHERE id = 1",
            params![now],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn mark_polled(&self, now: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute("UPDATE sync_meta SET last_poll_at = ?1 WHERE id = 1", params![now])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn upsert_shared_drives(&self, drives: &[SharedDrive]) -> CoreResult<()> {
        let now = Utc::now().timestamp();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        for drive in drives {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT inode FROM nodes WHERE remote_id = ?1",
                    params![&drive.id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(db_err)?;

            let safe = sanitize_name(&drive.name);
            if let Some(inode) = existing {
                tx.execute(
                    "UPDATE nodes SET name = ?1, parent_remote_id = ?2, parent_inode = ?3,
                     drive_id = ?4, trashed = 0 WHERE inode = ?5",
                    params![
                        safe,
                        SHARED_DRIVES_REMOTE_ID,
                        SHARED_DRIVES_ROOT_INODE as i64,
                        &drive.id,
                        inode
                    ],
                )
                .map_err(db_err)?;
            } else {
                let inode = alloc_inode(&tx)?;
                let temp_display = format!("__driveway_tmp__{inode}");
                tx.execute(
                    "INSERT INTO nodes (
                        inode, remote_id, parent_remote_id, parent_inode, drive_id,
                        name, display_name, kind, mime_type, size, mtime, ctime, created_at,
                        trashed, read_only, local_state
                    ) VALUES (?1, ?2, ?3, ?4, ?2, ?5, ?6, 'folder',
                              'application/vnd.google-apps.folder', 0, ?7, ?7, ?7, 0, 0, 'cloud_only')",
                    params![
                        inode as i64,
                        &drive.id,
                        SHARED_DRIVES_REMOTE_ID,
                        SHARED_DRIVES_ROOT_INODE as i64,
                        &drive.name,
                        temp_display,
                        now
                    ],
                )
                .map_err(db_err)?;
            }
        }

        recompute_sibling_names(&tx, SHARED_DRIVES_ROOT_INODE)?;
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn upsert_remote_nodes(&self, nodes: &[RemoteNode]) -> CoreResult<UpsertReport> {
        let mut report = UpsertReport::default();
        if nodes.is_empty() {
            return Ok(report);
        }

        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let root_remote_id: Option<String> = tx
            .query_row("SELECT root_remote_id FROM sync_meta WHERE id = 1", [], |r| r.get(0))
            .optional()
            .map_err(db_err)?;
        let mut affected_parents: BTreeSet<u64> = BTreeSet::new();
        let mut invalidated_inodes: BTreeSet<u64> = BTreeSet::new();

        for node in nodes {
            if Some(node.remote_id.as_str()) == root_remote_id.as_deref() {
                continue;
            }
            let effective_size = effective_node_size(node);
            let existing = query_node_by_remote_id_tx(&tx, &node.remote_id)?;

            if let Some(ex) = existing {
                if ex.dirty {
                    let remote_changed = node.trashed
                        || (node.md5.is_some() && node.md5 != ex.md5)
                        || (node.revision_id.is_some() && node.revision_id != ex.revision_id);
                    if remote_changed {
                        let local_path = inode_to_path_tx(&tx, ex.inode)?;
                        report.conflicts.push(ConflictCandidate {
                            inode: ex.inode,
                            remote_id: ex.remote_id.clone(),
                            local_path,
                            local_md5: ex.md5.clone(),
                            remote_md5: node.md5.clone(),
                            base_revision_id: ex.revision_id.clone(),
                            remote_revision_id: node.revision_id.clone(),
                            remote_node: node.clone(),
                        });
                    }
                    continue;
                }

                let content_changed = node.kind == NodeKind::File
                    && (node.md5 != ex.md5
                        || node.revision_id != ex.revision_id
                        || effective_size != ex.size);
                let new_gen = if content_changed {
                    ex.generation + 1
                } else {
                    ex.generation
                };
                if content_changed {
                    report.generation_bumped_inodes.push((ex.inode, new_gen));
                    if ex.pinned {
                        report.updated_pinned_inodes.push(ex.inode);
                    }
                }

                if let Some(old_parent) = ex.parent_inode {
                    affected_parents.insert(old_parent);
                }
                let new_parent_inode = resolve_parent_inode_tx(&tx, node)?;
                if let Some(np) = new_parent_inode {
                    affected_parents.insert(np);
                }

                let entry_changed = ex.parent_inode != new_parent_inode
                    || ex.name != node.name
                    || ex.trashed != node.trashed;
                if entry_changed {
                    if let Some(old_parent) = ex.parent_inode {
                        report
                            .invalidated_entries
                            .push((old_parent, ex.display_name.clone()));
                    }
                    invalidated_inodes.insert(ex.inode);
                }
                let temp_display = if entry_changed {
                    format!("__driveway_tmp__{}", ex.inode)
                } else {
                    ex.display_name.clone()
                };

                let next_state = compute_local_state_tx(&tx, ex.inode, new_gen, ex.pinned, false, false)?;

                tx.execute(
                    "UPDATE nodes SET
                        parent_remote_id = ?1,
                        parent_inode = ?2,
                        drive_id = ?3,
                        name = ?4,
                        display_name = ?5,
                        kind = ?6,
                        mime_type = ?7,
                        size = ?8,
                        mtime = ?9,
                        ctime = ?10,
                        created_at = ?11,
                        md5 = ?12,
                        revision_id = ?13,
                        generation = ?14,
                        trashed = ?15,
                        read_only = ?16,
                        target_remote_id = ?17,
                        web_view_link = ?18,
                        shared_with_me = ?19,
                        local_state = ?20
                     WHERE inode = ?21",
                    params![
                        node.parent_remote_id,
                        new_parent_inode.map(|v| v as i64),
                        node.drive_id,
                        node.name,
                        temp_display,
                        node.kind.as_str(),
                        node.mime_type,
                        effective_size as i64,
                        node.mtime,
                        node.ctime,
                        node.created_at,
                        node.md5,
                        node.revision_id,
                        new_gen as i64,
                        node.trashed as i64,
                        (!node.can_edit) as i64,
                        node.target_remote_id,
                        node.web_view_link,
                        node.shared_with_me as i64,
                        next_state.as_str(),
                        ex.inode as i64,
                    ],
                )
                .map_err(db_err)?;
                report.upserted_count += 1;
            } else {
                let inode = alloc_inode(&tx)?;
                let parent_inode = resolve_parent_inode_tx(&tx, node)?;
                if let Some(np) = parent_inode {
                    affected_parents.insert(np);
                }
                let temp_display = format!("__driveway_tmp__{inode}");

                tx.execute(
                    "INSERT INTO nodes (
                        inode, remote_id, parent_remote_id, parent_inode, drive_id,
                        name, display_name, kind, mime_type, size, mtime, ctime, created_at,
                        md5, revision_id, generation, trashed, read_only, target_remote_id,
                        web_view_link, shared_with_me, local_state, pinned, dirty, last_accessed_at
                    ) VALUES (
                        ?1, ?2, ?3, ?4, ?5,
                        ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                        ?14, ?15, 1, ?16, ?17, ?18,
                        ?19, ?20, 'cloud_only', 0, 0, 0
                    )",
                    params![
                        inode as i64,
                        node.remote_id,
                        node.parent_remote_id,
                        parent_inode.map(|v| v as i64),
                        node.drive_id,
                        node.name,
                        temp_display,
                        node.kind.as_str(),
                        node.mime_type,
                        effective_size as i64,
                        node.mtime,
                        node.ctime,
                        node.created_at,
                        node.md5,
                        node.revision_id,
                        node.trashed as i64,
                        (!node.can_edit) as i64,
                        node.target_remote_id,
                        node.web_view_link,
                        node.shared_with_me as i64,
                    ],
                )
                .map_err(db_err)?;
                invalidated_inodes.insert(inode);
                report.upserted_count += 1;
            }
        }

        for parent_inode in affected_parents {
            recompute_sibling_names(&tx, parent_inode)?;
        }
        for ino in invalidated_inodes {
            if let Ok(Some((Some(pi), dname))) = tx
                .query_row(
                    "SELECT parent_inode, display_name FROM nodes WHERE inode = ?1",
                    params![ino as i64],
                    |r| Ok((r.get::<_, Option<i64>>(0)?.map(|v| v as u64), r.get::<_, String>(1)?)),
                )
                .optional()
            {
                report.invalidated_entries.push((pi, dname));
            }
        }

        tx.commit().map_err(db_err)?;
        Ok(report)
    }

    pub fn relink_orphans(&self) -> CoreResult<usize> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        type OrphanRow = (u64, Option<String>, Option<String>, bool, String);
        let orphans: Vec<OrphanRow> = {
            let mut stmt = tx
                .prepare(
                    "SELECT inode, parent_remote_id, drive_id, shared_with_me, remote_id
                     FROM nodes
                     WHERE trashed = 0 AND inode >= ?1 AND parent_inode IS NULL",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map([FIRST_DYNAMIC_INODE as i64], |r| {
                    Ok((
                        r.get::<_, i64>(0)? as u64,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, String>(4)?,
                    ))
                })
                .map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(db_err)?);
            }
            out
        };

        let mut affected_parents: BTreeSet<u64> = BTreeSet::new();
        let mut linked = 0usize;

        for (inode, parent_remote_id, drive_id, shared_with_me, remote_id) in orphans {
            let mut resolved: Option<u64> = None;
            if let Some(ref prid) = parent_remote_id {
                resolved = tx
                    .query_row(
                        "SELECT inode FROM nodes WHERE remote_id = ?1 AND trashed = 0",
                        params![prid],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()
                    .map_err(db_err)?
                    .map(|v| v as u64);
            }
            if resolved.is_none() && shared_with_me {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT inode FROM nodes WHERE inode = ?1 AND trashed = 0",
                        [SHARED_WITH_ME_INODE as i64],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_err)?;
                if exists.is_some() {
                    resolved = Some(SHARED_WITH_ME_INODE);
                }
            }
            if resolved.is_none() {
                if let Some(ref did) = drive_id {
                    if did != &remote_id {
                        resolved = tx
                            .query_row(
                                "SELECT inode FROM nodes WHERE remote_id = ?1 AND trashed = 0",
                                params![did],
                                |r| r.get::<_, i64>(0),
                            )
                            .optional()
                            .map_err(db_err)?
                            .map(|v| v as u64);
                    }
                }
            }

            if let Some(pi) = resolved {
                let temp_display = format!("__driveway_tmp__{inode}");
                tx.execute(
                    "UPDATE nodes SET parent_inode = ?1, display_name = ?2 WHERE inode = ?3",
                    params![pi as i64, temp_display, inode as i64],
                )
                .map_err(db_err)?;
                affected_parents.insert(pi);
                linked += 1;
            }
        }

        for parent_inode in affected_parents {
            recompute_sibling_names(&tx, parent_inode)?;
        }

        tx.commit().map_err(db_err)?;
        Ok(linked)
    }

    pub fn remove_remote_node(&self, remote_id: &str) -> CoreResult<Option<u64>> {
        Ok(self.remove_remote_node_info(remote_id)?.map(|info| info.inode))
    }

    pub fn remove_remote_node_info(&self, remote_id: &str) -> CoreResult<Option<RemovedNodeInfo>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let row = query_node_by_remote_id_tx(&tx, remote_id)?;
        let Some(node) = row else {
            return Ok(None);
        };
        if node.inode < FIRST_DYNAMIC_INODE {
            return Ok(None);
        }
        tx.execute(
            "UPDATE nodes SET trashed = 1 WHERE inode = ?1",
            params![node.inode as i64],
        )
        .map_err(db_err)?;
        if let Some(pi) = node.parent_inode {
            recompute_sibling_names(&tx, pi)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(Some(RemovedNodeInfo {
            inode: node.inode,
            parent_inode: node.parent_inode,
            display_name: node.display_name,
        }))
    }

    pub fn apply_remote_snapshot_keep_remote(&self, node: &RemoteNode) -> CoreResult<Option<u64>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let existing = query_node_by_remote_id_tx(&tx, &node.remote_id)?;
        let Some(ex) = existing else {
            return Ok(None);
        };
        let new_gen = ex.generation + 1;
        let effective_size = effective_node_size(node);
        let new_parent_inode = resolve_parent_inode_tx(&tx, node)?.or(ex.parent_inode);
        let temp_display = format!("__driveway_tmp__{}", ex.inode);
        let next_state = if ex.pinned {
            LocalState::Pinned
        } else {
            LocalState::CloudOnly
        };

        tx.execute(
            "UPDATE nodes SET
                parent_remote_id = ?1, parent_inode = ?2, name = ?3, display_name = ?4,
                size = ?5, mtime = ?6, ctime = ?7, md5 = ?8, revision_id = ?9,
                generation = ?10, trashed = ?11, dirty = 0, local_state = ?12
             WHERE inode = ?13",
            params![
                node.parent_remote_id,
                new_parent_inode.map(|v| v as i64),
                node.name,
                temp_display,
                effective_size as i64,
                node.mtime,
                node.ctime,
                node.md5,
                node.revision_id,
                new_gen as i64,
                node.trashed as i64,
                next_state.as_str(),
                ex.inode as i64,
            ],
        )
        .map_err(db_err)?;

        if let Some(old_pi) = ex.parent_inode {
            recompute_sibling_names(&tx, old_pi)?;
        }
        if let Some(new_pi) = new_parent_inode {
            recompute_sibling_names(&tx, new_pi)?;
        }

        tx.commit().map_err(db_err)?;
        Ok(Some(new_gen))
    }

    pub fn get_node(&self, inode: u64) -> CoreResult<Option<NodeRow>> {
        let conn = self.lock();
        query_node_by_inode_conn(&conn, inode)
    }

    pub fn get_node_by_remote_id(&self, remote_id: &str) -> CoreResult<Option<NodeRow>> {
        let conn = self.lock();
        query_node_by_remote_id_conn(&conn, remote_id)
    }

    pub fn lookup_child(&self, parent_inode: u64, display_name: &str) -> CoreResult<Option<NodeRow>> {
        let conn = self.lock();
        conn.query_row(
            &format!("{NODE_SELECT} WHERE parent_inode = ?1 AND display_name = ?2 AND trashed = 0"),
            params![parent_inode as i64, display_name],
            row_to_node,
        )
        .optional()
        .map_err(db_err)
    }

    pub fn list_children(&self, parent_inode: u64) -> CoreResult<Vec<NodeRow>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "{NODE_SELECT} WHERE parent_inode = ?1 AND trashed = 0 ORDER BY kind = 'folder' DESC, display_name ASC"
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map([parent_inode as i64], row_to_node)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn resolve_path(&self, rel_path: &str) -> CoreResult<Option<NodeRow>> {
        let mut current = ROOT_INODE;
        for segment in rel_path.split('/') {
            if segment.is_empty() || segment == "." {
                continue;
            }
            match self.lookup_child(current, segment)? {
                Some(child) => current = child.inode,
                None => return Ok(None),
            }
        }
        self.get_node(current)
    }

    pub fn inode_to_path(&self, inode: u64) -> CoreResult<String> {
        let conn = self.lock();
        inode_to_path_tx(&conn, inode)
    }

    pub fn create_local_node(
        &self,
        parent_inode: u64,
        name: &str,
        kind: NodeKind,
        mime_type: &str,
    ) -> CoreResult<NodeRow> {
        let now = Utc::now().timestamp();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        let parent = query_node_by_inode_conn(&tx, parent_inode)?
            .ok_or_else(|| CoreError::NotFound(format!("parent inode {parent_inode}")))?;
        let inode = alloc_inode(&tx)?;
        let remote_id = format!("local:{}", Uuid::new_v4());
        let clean_name = sanitize_name(name);
        let temp_display = format!("__driveway_tmp__{inode}");

        tx.execute(
            "INSERT INTO nodes (
                inode, remote_id, parent_remote_id, parent_inode, drive_id,
                name, display_name, kind, mime_type, size, mtime, ctime, created_at,
                generation, trashed, read_only, shared_with_me, local_state, pinned, dirty, last_accessed_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, 0, ?10, ?10, ?10,
                1, 0, 0, 0, 'dirty', 0, 1, ?10
            )",
            params![
                inode as i64,
                remote_id,
                parent.remote_id,
                parent_inode as i64,
                parent.drive_id,
                clean_name,
                temp_display,
                kind.as_str(),
                mime_type,
                now
            ],
        )
        .map_err(db_err)?;

        recompute_sibling_names(&tx, parent_inode)?;
        let row = query_node_by_inode_conn(&tx, inode)?
            .ok_or_else(|| CoreError::Other("created node vanished".into()))?;
        tx.commit().map_err(db_err)?;
        Ok(row)
    }

    pub fn update_node_size_mtime(&self, inode: u64, size: u64, mtime: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE nodes SET size = ?1, mtime = ?2, dirty = 1, local_state = 'dirty', last_accessed_at = ?2
             WHERE inode = ?3",
            params![size as i64, mtime, inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn update_node_mtime(&self, inode: u64, mtime: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE nodes SET mtime = ?1 WHERE inode = ?2",
            params![mtime, inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn adopt_remote_identity_on_atomic_replace(
        &self,
        local_inode: u64,
        replaced_inode: u64,
        new_parent_inode: u64,
        new_name: &str,
    ) -> CoreResult<(NodeRow, Option<String>, Option<String>)> {
        let now = Utc::now().timestamp();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        let local = query_node_by_inode_conn(&tx, local_inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {local_inode}")))?;
        let replaced = query_node_by_inode_conn(&tx, replaced_inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {replaced_inode}")))?;
        let new_parent = query_node_by_inode_conn(&tx, new_parent_inode)?
            .ok_or_else(|| CoreError::NotFound(format!("parent inode {new_parent_inode}")))?;

        let detached_id = format!("replaced:{}:{}", replaced.inode, Uuid::new_v4().simple());
        tx.execute(
            "UPDATE nodes SET trashed = 1, remote_id = ?1 WHERE inode = ?2",
            params![detached_id, replaced.inode as i64],
        )
        .map_err(db_err)?;

        let clean_name = sanitize_name(new_name);
        let temp_display = format!("__driveway_tmp__{local_inode}");
        let pinned = local.pinned || replaced.pinned;
        tx.execute(
            "UPDATE nodes SET
                remote_id = ?1,
                parent_inode = ?2,
                parent_remote_id = ?3,
                drive_id = ?4,
                name = ?5,
                display_name = ?6,
                revision_id = ?7,
                pinned = ?8,
                dirty = 1,
                local_state = 'dirty',
                ctime = ?9
             WHERE inode = ?10",
            params![
                replaced.remote_id,
                new_parent_inode as i64,
                new_parent.remote_id,
                new_parent.drive_id,
                clean_name,
                temp_display,
                replaced.revision_id,
                pinned as i64,
                now,
                local_inode as i64,
            ],
        )
        .map_err(db_err)?;

        let mut affected = BTreeSet::new();
        if let Some(pi) = local.parent_inode {
            affected.insert(pi);
        }
        if let Some(pi) = replaced.parent_inode {
            affected.insert(pi);
        }
        affected.insert(new_parent_inode);
        for pi in affected {
            recompute_sibling_names(&tx, pi)?;
        }

        let updated = query_node_by_inode_conn(&tx, local_inode)?
            .ok_or_else(|| CoreError::Other("adopted node vanished".into()))?;
        tx.commit().map_err(db_err)?;
        Ok((updated, replaced.revision_id, replaced.md5))
    }

    pub fn mark_dirty(
        &self,
        inode: u64,
        new_size: u64,
        new_mtime: i64,
        local_md5: Option<&str>,
    ) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE nodes SET size = ?1, mtime = ?2, md5 = COALESCE(?3, md5),
             dirty = 1, local_state = 'dirty', last_accessed_at = ?2
             WHERE inode = ?4",
            params![new_size as i64, new_mtime, local_md5, inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn rename_local_node(
        &self,
        inode: u64,
        new_parent_inode: u64,
        new_name: &str,
    ) -> CoreResult<NodeRow> {
        let now = Utc::now().timestamp();
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;

        let existing = query_node_by_inode_conn(&tx, inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        let new_parent = query_node_by_inode_conn(&tx, new_parent_inode)?
            .ok_or_else(|| CoreError::NotFound(format!("parent inode {new_parent_inode}")))?;

        let clean_name = sanitize_name(new_name);
        let temp_display = format!("__driveway_tmp__{inode}");

        tx.execute(
            "UPDATE nodes SET
                parent_inode = ?1,
                parent_remote_id = ?2,
                drive_id = ?3,
                name = ?4,
                display_name = ?5,
                ctime = ?6
             WHERE inode = ?7",
            params![
                new_parent_inode as i64,
                new_parent.remote_id,
                new_parent.drive_id,
                clean_name,
                temp_display,
                now,
                inode as i64,
            ],
        )
        .map_err(db_err)?;

        if let Some(old_pi) = existing.parent_inode {
            recompute_sibling_names(&tx, old_pi)?;
        }
        recompute_sibling_names(&tx, new_parent_inode)?;

        let row = query_node_by_inode_conn(&tx, inode)?
            .ok_or_else(|| CoreError::Other("renamed node vanished".into()))?;
        tx.commit().map_err(db_err)?;
        Ok(row)
    }

    pub fn trash_local_node(&self, inode: u64) -> CoreResult<Option<NodeRow>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let Some(existing) = query_node_by_inode_conn(&tx, inode)? else {
            return Ok(None);
        };
        tx.execute(
            "UPDATE nodes SET trashed = 1 WHERE inode = ?1",
            params![inode as i64],
        )
        .map_err(db_err)?;
        if let Some(pi) = existing.parent_inode {
            recompute_sibling_names(&tx, pi)?;
        }
        tx.commit().map_err(db_err)?;
        Ok(Some(existing))
    }

    pub fn restore_trashed_node(&self, inode: u64) -> CoreResult<Option<NodeRow>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let Some(existing) = query_node_by_inode_conn(&tx, inode)? else {
            return Ok(None);
        };

        // Restore any trashed ancestor folders along the chain up to root.
        let mut cur_parent = existing.parent_inode;
        let mut affected_parents = BTreeSet::new();
        while let Some(pi) = cur_parent {
            let Some(pnode) = query_node_by_inode_conn(&tx, pi)? else {
                break;
            };
            if pnode.trashed {
                let tmp = format!("__driveway_tmp__{}", pnode.inode);
                tx.execute(
                    "UPDATE nodes SET trashed = 0, display_name = ?1 WHERE inode = ?2",
                    params![tmp, pnode.inode as i64],
                )
                .map_err(db_err)?;
                if let Some(gp) = pnode.parent_inode {
                    affected_parents.insert(gp);
                }
            }
            cur_parent = pnode.parent_inode;
        }

        let tmp = format!("__driveway_tmp__{inode}");
        tx.execute(
            "UPDATE nodes SET trashed = 0, display_name = ?1 WHERE inode = ?2",
            params![tmp, inode as i64],
        )
        .map_err(db_err)?;
        if let Some(pi) = existing.parent_inode {
            affected_parents.insert(pi);
        }
        for pi in affected_parents {
            recompute_sibling_names(&tx, pi)?;
        }

        let restored = query_node_by_inode_conn(&tx, inode)?;
        tx.commit().map_err(db_err)?;
        Ok(restored)
    }

    // --- Pending Deletions ---

    pub fn insert_pending_deletion(
        &self,
        inode: u64,
        remote_id: &str,
        local_path: &str,
        kind: NodeKind,
        size: u64,
    ) -> CoreResult<i64> {
        let now = Utc::now().timestamp();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO pending_deletions (inode, remote_id, local_path, kind, size, status, detected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6)",
            params![
                inode as i64,
                remote_id,
                local_path,
                kind.as_str(),
                size as i64,
                now
            ],
        )
        .map_err(db_err)?;
        Ok(conn.last_insert_rowid())
    }

    pub fn list_pending_deletions(&self) -> CoreResult<Vec<PendingDeletionRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, inode, remote_id, local_path, kind, size, status, detected_at
                 FROM pending_deletions
                 WHERE status = 'pending'
                 ORDER BY detected_at ASC, id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], row_to_pending_deletion)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn get_pending_deletion(&self, id: i64) -> CoreResult<Option<PendingDeletionRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, inode, remote_id, local_path, kind, size, status, detected_at
             FROM pending_deletions
             WHERE id = ?1",
            params![id],
            row_to_pending_deletion,
        )
        .optional()
        .map_err(db_err)
    }

    pub fn update_pending_deletion_status(
        &self,
        id: i64,
        status: PendingDeletionStatus,
    ) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE pending_deletions SET status = ?1 WHERE id = ?2",
            params![status.as_str(), id],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn mark_synced(&self, inode: u64, remote: &RemoteNode, new_gen: u64) -> CoreResult<()> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let existing = query_node_by_inode_conn(&tx, inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;

        let old_remote_id = existing.remote_id.clone();
        let state = if existing.pinned {
            LocalState::Pinned
        } else {
            LocalState::Cached
        };

        tx.execute(
            "UPDATE nodes SET
                remote_id = ?1,
                size = ?2,
                mtime = ?3,
                md5 = ?4,
                revision_id = ?5,
                generation = ?6,
                dirty = 0,
                local_state = ?7
             WHERE inode = ?8",
            params![
                remote.remote_id,
                remote.size as i64,
                remote.mtime,
                remote.md5,
                remote.revision_id,
                new_gen as i64,
                state.as_str(),
                inode as i64,
            ],
        )
        .map_err(db_err)?;

        if old_remote_id != remote.remote_id {
            tx.execute(
                "UPDATE nodes SET parent_remote_id = ?1 WHERE parent_remote_id = ?2",
                params![remote.remote_id, old_remote_id],
            )
            .map_err(db_err)?;
        }

        tx.commit().map_err(db_err)?;
        Ok(())
    }

    pub fn set_local_state(&self, inode: u64, state: LocalState) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE nodes SET local_state = ?1 WHERE inode = ?2",
            params![state.as_str(), inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn refresh_local_state(&self, inode: u64) -> CoreResult<LocalState> {
        let conn = self.lock();
        let node = query_node_by_inode_conn(&conn, inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        let state = compute_local_state_tx(&conn, inode, node.generation, node.pinned, node.dirty, false)?;
        conn.execute(
            "UPDATE nodes SET local_state = ?1 WHERE inode = ?2",
            params![state.as_str(), inode as i64],
        )
        .map_err(db_err)?;
        Ok(state)
    }

    pub fn set_pinned(&self, inode: u64, pinned: bool, recursive: bool) -> CoreResult<Vec<u64>> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let Some(root) = query_node_by_inode_conn(&tx, inode)? else {
            return Err(CoreError::NotFound(format!("inode {inode}")));
        };

        let mut target_inodes = vec![root.inode];
        if recursive && root.kind.is_dir() {
            let mut stack = vec![root.inode];
            while let Some(dir_ino) = stack.pop() {
                let mut stmt = tx
                    .prepare("SELECT inode, kind FROM nodes WHERE parent_inode = ?1 AND trashed = 0")
                    .map_err(db_err)?;
                let children: Vec<(u64, String)> = stmt
                    .query_map([dir_ino as i64], |r| {
                        Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
                    })
                    .map_err(db_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(db_err)?;
                for (child_ino, kind_str) in children {
                    target_inodes.push(child_ino);
                    if NodeKind::parse(&kind_str).is_dir() {
                        stack.push(child_ino);
                    }
                }
            }
        }

        let mut file_inodes = Vec::new();
        for ino in target_inodes {
            let node = query_node_by_inode_conn(&tx, ino)?.unwrap();
            let state = compute_local_state_tx(&tx, ino, node.generation, pinned, node.dirty, false)?;
            tx.execute(
                "UPDATE nodes SET pinned = ?1, local_state = ?2 WHERE inode = ?3",
                params![pinned as i64, state.as_str(), ino as i64],
            )
            .map_err(db_err)?;
            if node.kind == NodeKind::File {
                file_inodes.push(ino);
            }
        }

        tx.commit().map_err(db_err)?;
        Ok(file_inodes)
    }

    pub fn list_pinned_files(&self) -> CoreResult<Vec<NodeRow>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "{NODE_SELECT} WHERE pinned = 1 AND kind = 'file' AND trashed = 0"
            ))
            .map_err(db_err)?;
        let rows = stmt.query_map([], row_to_node).map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn touch_node(&self, inode: u64, now: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE nodes SET last_accessed_at = ?1 WHERE inode = ?2",
            params![now, inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn flush_touches(
        &self,
        chunk_touches: &[(u64, u64, u64, i64)],
        node_touches: &[(u64, i64)],
    ) -> CoreResult<()> {
        if chunk_touches.is_empty() && node_touches.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx
                .prepare(
                    "UPDATE cache_chunks SET last_accessed_at = ?1
                     WHERE inode = ?2 AND generation = ?3 AND chunk_index = ?4",
                )
                .map_err(db_err)?;
            for &(inode, generation, chunk_index, now) in chunk_touches {
                stmt.execute(params![now, inode as i64, generation as i64, chunk_index as i64])
                    .map_err(db_err)?;
            }
        }
        {
            let mut stmt = tx
                .prepare("UPDATE nodes SET last_accessed_at = ?1 WHERE inode = ?2")
                .map_err(db_err)?;
            for &(inode, now) in node_touches {
                stmt.execute(params![now, inode as i64]).map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    // --- Cache Chunk Index ---

    pub fn record_chunk(
        &self,
        inode: u64,
        generation: u64,
        chunk_index: u64,
        size: u64,
        now: i64,
    ) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO cache_chunks (inode, generation, chunk_index, size, last_accessed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(inode, generation, chunk_index) DO UPDATE SET
               size = excluded.size, last_accessed_at = excluded.last_accessed_at",
            params![
                inode as i64,
                generation as i64,
                chunk_index as i64,
                size as i64,
                now
            ],
        )
        .map_err(db_err)?;
        conn.execute(
            "UPDATE nodes SET last_accessed_at = ?1,
             local_state = CASE WHEN dirty = 0 AND pinned = 0 AND local_state = 'cloud_only' THEN 'cached' ELSE local_state END
             WHERE inode = ?2",
            params![now, inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn has_chunk(&self, inode: u64, generation: u64, chunk_index: u64) -> CoreResult<bool> {
        let conn = self.lock();
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM cache_chunks WHERE inode = ?1 AND generation = ?2 AND chunk_index = ?3",
                params![inode as i64, generation as i64, chunk_index as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(exists.is_some())
    }

    pub fn touch_chunk(
        &self,
        inode: u64,
        generation: u64,
        chunk_index: u64,
        now: i64,
    ) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE cache_chunks SET last_accessed_at = ?1
             WHERE inode = ?2 AND generation = ?3 AND chunk_index = ?4",
            params![now, inode as i64, generation as i64, chunk_index as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn list_chunks_for_inode(
        &self,
        inode: u64,
        generation: u64,
    ) -> CoreResult<Vec<CacheChunkRow>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT inode, generation, chunk_index, size, last_accessed_at
                 FROM cache_chunks WHERE inode = ?1 AND generation = ?2 ORDER BY chunk_index ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![inode as i64, generation as i64], |r| {
                Ok(CacheChunkRow {
                    inode: r.get::<_, i64>(0)? as u64,
                    generation: r.get::<_, i64>(1)? as u64,
                    chunk_index: r.get::<_, i64>(2)? as u64,
                    size: r.get::<_, i64>(3)? as u64,
                    last_accessed_at: r.get(4)?,
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn delete_chunk(&self, inode: u64, generation: u64, chunk_index: u64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM cache_chunks WHERE inode = ?1 AND generation = ?2 AND chunk_index = ?3",
            params![inode as i64, generation as i64, chunk_index as i64],
        )
        .map_err(db_err)?;
        if let Some(node) = query_node_by_inode_conn(&conn, inode)? {
            let state = compute_local_state_tx(
                &conn,
                inode,
                node.generation,
                node.pinned,
                node.dirty,
                false,
            )?;
            conn.execute(
                "UPDATE nodes SET local_state = ?1 WHERE inode = ?2",
                params![state.as_str(), inode as i64],
            )
            .map_err(db_err)?;
        }
        Ok(())
    }

    pub fn delete_stale_generations(&self, inode: u64, keep_generation: u64) -> CoreResult<Vec<u64>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT DISTINCT generation FROM cache_chunks WHERE inode = ?1 AND generation != ?2",
            )
            .map_err(db_err)?;
        let gens: Vec<u64> = stmt
            .query_map(params![inode as i64, keep_generation as i64], |r| {
                Ok(r.get::<_, i64>(0)? as u64)
            })
            .map_err(db_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db_err)?;
        conn.execute(
            "DELETE FROM cache_chunks WHERE inode = ?1 AND generation != ?2",
            params![inode as i64, keep_generation as i64],
        )
        .map_err(db_err)?;
        Ok(gens)
    }

    pub fn cache_stats(&self) -> CoreResult<CacheStats> {
        let conn = self.lock();
        let (total_bytes, chunk_count): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(size), 0), COUNT(*) FROM cache_chunks",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(db_err)?;
        let pinned_bytes: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(c.size), 0)
                 FROM cache_chunks c JOIN nodes n ON n.inode = c.inode
                 WHERE n.pinned = 1",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        let dirty_bytes: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(size), 0) FROM nodes WHERE dirty = 1 AND trashed = 0",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        let evictable_bytes: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(c.size), 0)
                 FROM cache_chunks c JOIN nodes n ON n.inode = c.inode
                 WHERE n.pinned = 0 AND n.dirty = 0 AND n.local_state != 'conflict'",
                [],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(CacheStats {
            total_bytes: total_bytes as u64,
            chunk_count: chunk_count as u64,
            pinned_bytes: pinned_bytes as u64,
            dirty_bytes: dirty_bytes as u64,
            evictable_bytes: evictable_bytes as u64,
        })
    }

    pub fn get_evictable_chunks(
        &self,
        exclude_open: &HashSet<(u64, u64)>,
        limit: usize,
    ) -> CoreResult<Vec<CacheChunkRow>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT c.inode, c.generation, c.chunk_index, c.size, c.last_accessed_at
                 FROM cache_chunks c
                 JOIN nodes n ON n.inode = c.inode
                 WHERE n.pinned = 0 AND n.dirty = 0 AND n.local_state != 'conflict'
                 ORDER BY c.last_accessed_at ASC, c.inode ASC, c.chunk_index ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CacheChunkRow {
                    inode: r.get::<_, i64>(0)? as u64,
                    generation: r.get::<_, i64>(1)? as u64,
                    chunk_index: r.get::<_, i64>(2)? as u64,
                    size: r.get::<_, i64>(3)? as u64,
                    last_accessed_at: r.get(4)?,
                })
            })
            .map_err(db_err)?;

        let mut out = Vec::new();
        for row in rows {
            let chunk = row.map_err(db_err)?;
            if exclude_open.contains(&(chunk.inode, chunk.generation)) {
                continue;
            }
            out.push(chunk);
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    // --- Upload Queue ---

    pub fn enqueue_upload(
        &self,
        inode: u64,
        op_kind: UploadOpKind,
        payload_json: &str,
    ) -> CoreResult<i64> {
        let now = Utc::now().timestamp();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO upload_queue (inode, op_kind, payload_json, next_retry_at, created_at)
             VALUES (?1, ?2, ?3, 0, ?4)",
            params![inode as i64, op_kind.as_str(), payload_json, now],
        )
        .map_err(db_err)?;
        Ok(conn.last_insert_rowid())
    }

    pub fn cached_bytes_for_inode(&self, inode: u64, generation: u64) -> CoreResult<u64> {
        let conn = self.lock();
        let bytes: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(size), 0) FROM cache_chunks WHERE inode = ?1 AND generation = ?2",
                params![inode as i64, generation as i64],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(bytes.max(0) as u64)
    }

    pub fn total_node_count(&self) -> CoreResult<u64> {
        let conn = self.lock();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM nodes WHERE trashed = 0", [], |r| r.get(0))
            .map_err(db_err)?;
        Ok(n.max(0) as u64)
    }

    pub fn search_nodes(&self, query: &str, limit: usize) -> CoreResult<Vec<NodeRow>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let escaped = trimmed
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let conn = self.lock();
        let mut stmt = conn
            .prepare(&format!(
                "{NODE_SELECT} WHERE trashed = 0 AND inode != ?1 AND display_name LIKE ?2 ESCAPE '\\' COLLATE NOCASE
                 ORDER BY kind = 'folder' DESC, display_name ASC LIMIT ?3"
            ))
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![ROOT_INODE as i64, pattern, limit as i64], row_to_node)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn peek_due_upload(&self, now: i64) -> CoreResult<Option<UploadJob>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, inode, op_kind, payload_json, upload_uri, uploaded_bytes,
                    attempts, next_retry_at, last_error, created_at
             FROM upload_queue
             WHERE next_retry_at <= ?1
             ORDER BY id ASC
             LIMIT 1",
            params![now],
            row_to_upload_job,
        )
        .optional()
        .map_err(db_err)
    }

    pub fn list_due_uploads(&self, now: i64, limit: usize) -> CoreResult<Vec<UploadJob>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, inode, op_kind, payload_json, upload_uri, uploaded_bytes,
                        attempts, next_retry_at, last_error, created_at
                 FROM upload_queue
                 WHERE next_retry_at <= ?1
                 ORDER BY id ASC
                 LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![now, limit as i64], row_to_upload_job)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn list_pending_uploads(&self) -> CoreResult<Vec<UploadJob>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, inode, op_kind, payload_json, upload_uri, uploaded_bytes,
                        attempts, next_retry_at, last_error, created_at
                 FROM upload_queue ORDER BY id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt.query_map([], row_to_upload_job).map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn set_upload_uri(&self, job_id: i64, uri: &str) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE upload_queue SET upload_uri = ?1 WHERE id = ?2",
            params![uri, job_id],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn set_upload_progress(&self, job_id: i64, uploaded_bytes: u64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE upload_queue SET uploaded_bytes = ?1 WHERE id = ?2",
            params![uploaded_bytes as i64, job_id],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn complete_upload(&self, job_id: i64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM upload_queue WHERE id = ?1", params![job_id])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn fail_upload_with_backoff(
        &self,
        job_id: i64,
        next_retry_at: i64,
        error: &str,
    ) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE upload_queue
             SET attempts = attempts + 1, next_retry_at = ?1, last_error = ?2
             WHERE id = ?3",
            params![next_retry_at, error, job_id],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn cancel_uploads_for_inode(&self, inode: u64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM upload_queue WHERE inode = ?1",
            params![inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn cancel_content_uploads_for_inode(&self, inode: u64) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM upload_queue WHERE inode = ?1 AND op_kind IN ('create_file', 'update_content')",
            params![inode as i64],
        )
        .map_err(db_err)?;
        Ok(())
    }

    // --- Conflicts ---

    #[allow(clippy::too_many_arguments)]
    pub fn insert_conflict(
        &self,
        inode: u64,
        remote_id: &str,
        local_path: &str,
        local_md5: Option<&str>,
        remote_md5: Option<&str>,
        base_revision_id: Option<&str>,
        remote_revision_id: Option<&str>,
        staging_path: &str,
    ) -> CoreResult<i64> {
        let now = Utc::now().timestamp();
        let conn = self.lock();
        conn.execute(
            "INSERT INTO conflicts (
                inode, remote_id, local_path, local_md5, remote_md5,
                base_revision_id, remote_revision_id, staging_path, status, detected_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9)",
            params![
                inode as i64,
                remote_id,
                local_path,
                local_md5,
                remote_md5,
                base_revision_id,
                remote_revision_id,
                staging_path,
                now
            ],
        )
        .map_err(db_err)?;
        let id = conn.last_insert_rowid();
        conn.execute(
            "UPDATE nodes SET local_state = 'conflict' WHERE inode = ?1",
            params![inode as i64],
        )
        .map_err(db_err)?;
        Ok(id)
    }

    pub fn list_open_conflicts(&self) -> CoreResult<Vec<ConflictRecord>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, inode, remote_id, local_path, local_md5, remote_md5,
                        base_revision_id, remote_revision_id, staging_path, status, detected_at
                 FROM conflicts WHERE status = 'open' ORDER BY detected_at ASC, id ASC",
            )
            .map_err(db_err)?;
        let rows = stmt.query_map([], row_to_conflict).map_err(db_err)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn get_conflict(&self, conflict_id: i64) -> CoreResult<Option<ConflictRecord>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT id, inode, remote_id, local_path, local_md5, remote_md5,
                    base_revision_id, remote_revision_id, staging_path, status, detected_at
             FROM conflicts WHERE id = ?1",
            params![conflict_id],
            row_to_conflict,
        )
        .optional()
        .map_err(db_err)
    }

    pub fn update_conflict_status(&self, conflict_id: i64, status: ConflictStatus) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "UPDATE conflicts SET status = ?1 WHERE id = ?2",
            params![status.as_str(), conflict_id],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn get_backup_file(
        &self,
        backup_id: &str,
        rel_path: &str,
    ) -> CoreResult<Option<BackupFileRow>> {
        let conn = self.lock();
        conn.query_row(
            "SELECT backup_id, rel_path, inode, size, mtime, md5, last_seen_at
             FROM backup_files WHERE backup_id = ?1 AND rel_path = ?2",
            params![backup_id, rel_path],
            row_to_backup_file,
        )
        .optional()
        .map_err(db_err)
    }

    pub fn upsert_backup_file(&self, row: &BackupFileRow) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "INSERT INTO backup_files (backup_id, rel_path, inode, size, mtime, md5, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(backup_id, rel_path) DO UPDATE SET
                 inode = excluded.inode,
                 size = excluded.size,
                 mtime = excluded.mtime,
                 md5 = excluded.md5,
                 last_seen_at = excluded.last_seen_at",
            params![
                row.backup_id,
                row.rel_path,
                row.inode as i64,
                row.size as i64,
                row.mtime,
                row.md5,
                row.last_seen_at,
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn list_backup_files(&self, backup_id: &str) -> CoreResult<Vec<BackupFileRow>> {
        let conn = self.lock();
        let mut stmt = conn
            .prepare(
                "SELECT backup_id, rel_path, inode, size, mtime, md5, last_seen_at
                 FROM backup_files WHERE backup_id = ?1 ORDER BY rel_path ASC",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([backup_id], row_to_backup_file)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn delete_backup_file(&self, backup_id: &str, rel_path: &str) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute(
            "DELETE FROM backup_files WHERE backup_id = ?1 AND rel_path = ?2",
            params![backup_id, rel_path],
        )
        .map_err(db_err)?;
        Ok(())
    }

    pub fn delete_backup_files_for_backup(&self, backup_id: &str) -> CoreResult<()> {
        let conn = self.lock();
        conn.execute("DELETE FROM backup_files WHERE backup_id = ?1", [backup_id])
            .map_err(db_err)?;
        Ok(())
    }

    pub fn count_backup_files(&self, backup_id: &str) -> CoreResult<usize> {
        let conn = self.lock();
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM backup_files WHERE backup_id = ?1",
                [backup_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        Ok(n as usize)
    }

    /// Rewrites cached staging paths stored inside `conflicts` and `upload_queue` when the
    /// account's cache directory is relocated.
    pub fn rewrite_cache_path_prefix(&self, old_prefix: &str, new_prefix: &str) -> CoreResult<usize> {
        let mut conn = self.lock();
        let tx = conn.transaction().map_err(db_err)?;
        let mut updated = 0usize;

        let conflict_rows: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, staging_path FROM conflicts")
                .map_err(db_err)?;
            let iter = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(db_err)?;
            iter.collect::<Result<Vec<_>, _>>().map_err(db_err)?
        };
        for (id, staging_path) in conflict_rows {
            if let Some(rest) = staging_path.strip_prefix(old_prefix) {
                let next = format!("{new_prefix}{rest}");
                tx.execute(
                    "UPDATE conflicts SET staging_path = ?1 WHERE id = ?2",
                    params![next, id],
                )
                .map_err(db_err)?;
                updated += 1;
            }
        }

        let job_rows: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, payload_json FROM upload_queue")
                .map_err(db_err)?;
            let iter = stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .map_err(db_err)?;
            iter.collect::<Result<Vec<_>, _>>().map_err(db_err)?
        };
        for (id, payload_json) in job_rows {
            let Ok(mut val) = serde_json::from_str::<serde_json::Value>(&payload_json) else {
                continue;
            };
            let Some(orig) = val.get("staging_path").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some(rest) = orig.strip_prefix(old_prefix) {
                let next = format!("{new_prefix}{rest}");
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("staging_path".into(), serde_json::Value::String(next));
                }
                let encoded = serde_json::to_string(&val)
                    .map_err(|e| CoreError::Other(format!("encode upload payload: {e}")))?;
                tx.execute(
                    "UPDATE upload_queue SET payload_json = ?1 WHERE id = ?2",
                    params![encoded, id],
                )
                .map_err(db_err)?;
                updated += 1;
            }
        }

        tx.commit().map_err(db_err)?;
        Ok(updated)
    }
}

fn row_to_backup_file(r: &Row<'_>) -> rusqlite::Result<BackupFileRow> {
    Ok(BackupFileRow {
        backup_id: r.get(0)?,
        rel_path: r.get(1)?,
        inode: r.get::<_, i64>(2)? as u64,
        size: r.get::<_, i64>(3)? as u64,
        mtime: r.get(4)?,
        md5: r.get(5)?,
        last_seen_at: r.get(6)?,
    })
}

const NODE_SELECT: &str = "
    SELECT inode, remote_id, parent_remote_id, parent_inode, drive_id,
           name, display_name, kind, mime_type, size, mtime, ctime, created_at,
           md5, revision_id, generation, trashed, read_only, target_remote_id,
           web_view_link, shared_with_me, local_state, pinned, dirty, last_accessed_at
    FROM nodes
";

fn row_to_node(r: &Row<'_>) -> rusqlite::Result<NodeRow> {
    Ok(NodeRow {
        inode: r.get::<_, i64>(0)? as u64,
        remote_id: r.get(1)?,
        parent_remote_id: r.get(2)?,
        parent_inode: r.get::<_, Option<i64>>(3)?.map(|v| v as u64),
        drive_id: r.get(4)?,
        name: r.get(5)?,
        display_name: r.get(6)?,
        kind: NodeKind::parse(&r.get::<_, String>(7)?),
        mime_type: r.get(8)?,
        size: r.get::<_, i64>(9)? as u64,
        mtime: r.get(10)?,
        ctime: r.get(11)?,
        created_at: r.get(12)?,
        md5: r.get(13)?,
        revision_id: r.get(14)?,
        generation: r.get::<_, i64>(15)? as u64,
        trashed: r.get::<_, i64>(16)? != 0,
        read_only: r.get::<_, i64>(17)? != 0,
        target_remote_id: r.get(18)?,
        web_view_link: r.get(19)?,
        shared_with_me: r.get::<_, i64>(20)? != 0,
        local_state: LocalState::parse(&r.get::<_, String>(21)?),
        pinned: r.get::<_, i64>(22)? != 0,
        dirty: r.get::<_, i64>(23)? != 0,
        last_accessed_at: r.get(24)?,
    })
}

fn row_to_pending_deletion(r: &Row<'_>) -> rusqlite::Result<PendingDeletionRecord> {
    Ok(PendingDeletionRecord {
        id: r.get(0)?,
        inode: r.get::<_, i64>(1)? as u64,
        remote_id: r.get(2)?,
        local_path: r.get(3)?,
        kind: NodeKind::parse(&r.get::<_, String>(4)?),
        size: r.get::<_, i64>(5)? as u64,
        status: PendingDeletionStatus::parse(&r.get::<_, String>(6)?),
        detected_at: r.get(7)?,
    })
}

fn row_to_upload_job(r: &Row<'_>) -> rusqlite::Result<UploadJob> {
    Ok(UploadJob {
        id: r.get(0)?,
        inode: r.get::<_, i64>(1)? as u64,
        op_kind: UploadOpKind::parse(&r.get::<_, String>(2)?),
        payload_json: r.get(3)?,
        upload_uri: r.get(4)?,
        uploaded_bytes: r.get::<_, i64>(5)? as u64,
        attempts: r.get::<_, i64>(6)? as u32,
        next_retry_at: r.get(7)?,
        last_error: r.get(8)?,
        created_at: r.get(9)?,
    })
}

fn row_to_conflict(r: &Row<'_>) -> rusqlite::Result<ConflictRecord> {
    Ok(ConflictRecord {
        id: r.get(0)?,
        inode: r.get::<_, i64>(1)? as u64,
        remote_id: r.get(2)?,
        local_path: r.get(3)?,
        local_md5: r.get(4)?,
        remote_md5: r.get(5)?,
        base_revision_id: r.get(6)?,
        remote_revision_id: r.get(7)?,
        staging_path: r.get(8)?,
        status: ConflictStatus::parse(&r.get::<_, String>(9)?),
        detected_at: r.get(10)?,
    })
}

fn query_node_by_inode_conn(conn: &Connection, inode: u64) -> CoreResult<Option<NodeRow>> {
    conn.query_row(
        &format!("{NODE_SELECT} WHERE inode = ?1"),
        params![inode as i64],
        row_to_node,
    )
    .optional()
    .map_err(db_err)
}

fn query_node_by_remote_id_conn(conn: &Connection, remote_id: &str) -> CoreResult<Option<NodeRow>> {
    conn.query_row(
        &format!("{NODE_SELECT} WHERE remote_id = ?1"),
        params![remote_id],
        row_to_node,
    )
    .optional()
    .map_err(db_err)
}

fn query_node_by_remote_id_tx(tx: &Transaction<'_>, remote_id: &str) -> CoreResult<Option<NodeRow>> {
    query_node_by_remote_id_conn(tx, remote_id)
}

fn alloc_inode(tx: &Transaction<'_>) -> CoreResult<u64> {
    let next: i64 = tx
        .query_row("SELECT next_inode FROM sync_meta WHERE id = 1", [], |r| r.get(0))
        .optional()
        .map_err(db_err)?
        .unwrap_or(FIRST_DYNAMIC_INODE as i64);
    let max_existing: i64 = tx
        .query_row("SELECT COALESCE(MAX(inode), 99) FROM nodes", [], |r| r.get(0))
        .map_err(db_err)?;
    let allocated = next.max(max_existing + 1).max(FIRST_DYNAMIC_INODE as i64);
    tx.execute(
        "UPDATE sync_meta SET next_inode = ?1 WHERE id = 1",
        params![allocated + 1],
    )
    .map_err(db_err)?;
    Ok(allocated as u64)
}

fn effective_node_size(node: &RemoteNode) -> u64 {
    if node.kind == NodeKind::GoogleDocStub {
        render_gdoc_desktop_stub(
            &node.name,
            &node.mime_type,
            node.web_view_link.as_deref(),
            &node.remote_id,
        )
        .len() as u64
    } else {
        node.size
    }
}

fn resolve_parent_inode_tx(tx: &Transaction<'_>, node: &RemoteNode) -> CoreResult<Option<u64>> {
    if let Some(ref prid) = node.parent_remote_id {
        if let Some(parent_ino) = tx
            .query_row(
                "SELECT inode FROM nodes WHERE remote_id = ?1 AND trashed = 0",
                params![prid],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(db_err)?
        {
            return Ok(Some(parent_ino as u64));
        }
    }
    if node.shared_with_me {
        let has_swm: Option<i64> = tx
            .query_row(
                "SELECT inode FROM nodes WHERE inode = ?1 AND trashed = 0",
                [SHARED_WITH_ME_INODE as i64],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        if has_swm.is_some() {
            return Ok(Some(SHARED_WITH_ME_INODE));
        }
    }
    if let Some(ref did) = node.drive_id {
        if did != &node.remote_id {
            if let Some(drive_ino) = tx
                .query_row(
                    "SELECT inode FROM nodes WHERE remote_id = ?1 AND trashed = 0",
                    params![did],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_err(db_err)?
            {
                return Ok(Some(drive_ino as u64));
            }
        }
    }
    Ok(None)
}

fn compute_local_state_tx(
    conn: &Connection,
    inode: u64,
    generation: u64,
    pinned: bool,
    dirty: bool,
    is_conflict: bool,
) -> CoreResult<LocalState> {
    if is_conflict {
        return Ok(LocalState::Conflict);
    }
    let has_open_conflict: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM conflicts WHERE inode = ?1 AND status = 'open' LIMIT 1",
            params![inode as i64],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    if has_open_conflict.is_some() {
        return Ok(LocalState::Conflict);
    }
    if dirty {
        return Ok(LocalState::Dirty);
    }
    if pinned {
        return Ok(LocalState::Pinned);
    }
    let has_chunk: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM cache_chunks WHERE inode = ?1 AND generation = ?2 LIMIT 1",
            params![inode as i64, generation as i64],
            |r| r.get(0),
        )
        .optional()
        .map_err(db_err)?;
    if has_chunk.is_some() {
        Ok(LocalState::Cached)
    } else {
        Ok(LocalState::CloudOnly)
    }
}

fn recompute_sibling_names(tx: &Transaction<'_>, parent_inode: u64) -> CoreResult<()> {
    let siblings: Vec<(u64, String, String, NodeKind, i64, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT inode, remote_id, name, kind, created_at, display_name
                 FROM nodes WHERE parent_inode = ?1 AND trashed = 0",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map([parent_inode as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u64,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    NodeKind::parse(&r.get::<_, String>(3)?),
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        out
    };

    if siblings.is_empty() {
        return Ok(());
    }

    let entries: Vec<SiblingEntry> = siblings
        .iter()
        .map(|(_, rid, name, kind, created_at, _)| SiblingEntry {
            remote_id: rid.clone(),
            raw_name: name.clone(),
            kind: *kind,
            created_at: *created_at,
        })
        .collect();
    let desired = disambiguate_siblings(&entries);

    let mut updates: Vec<(u64, String)> = Vec::new();
    for (inode, rid, _, _, _, current_display) in &siblings {
        let target = &desired[rid];
        if current_display != target {
            updates.push((*inode, target.clone()));
        }
    }
    if updates.is_empty() {
        return Ok(());
    }

    // Two-pass rename avoids transient UNIQUE constraint violations when siblings swap names.
    for (inode, _) in &updates {
        let tmp = format!("__driveway_tmp__{inode}");
        tx.execute(
            "UPDATE nodes SET display_name = ?1 WHERE inode = ?2",
            params![tmp, *inode as i64],
        )
        .map_err(db_err)?;
    }
    for (inode, final_name) in &updates {
        tx.execute(
            "UPDATE nodes SET display_name = ?1 WHERE inode = ?2",
            params![final_name, *inode as i64],
        )
        .map_err(db_err)?;
    }
    Ok(())
}

fn inode_to_path_tx(conn: &Connection, inode: u64) -> CoreResult<String> {
    if inode == ROOT_INODE {
        return Ok("/".to_string());
    }
    let mut parts = Vec::new();
    let mut cur = inode;
    let mut depth = 0usize;
    while cur != ROOT_INODE && depth < 128 {
        let row: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT display_name, parent_inode FROM nodes WHERE inode = ?1",
                params![cur as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(db_err)?;
        let Some((name, parent)) = row else {
            break;
        };
        parts.push(name);
        match parent {
            Some(p) => cur = p as u64,
            None => break,
        }
        depth += 1;
    }
    parts.reverse();
    Ok(format!("/{}", parts.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_store() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.init_roots("acc1", "u@example.com", "root-1", true, true)
            .unwrap();
        s
    }

    fn make_file(id: &str, parent: Option<&str>, name: &str, created: i64, md5: &str) -> RemoteNode {
        RemoteNode {
            remote_id: id.into(),
            parent_remote_id: parent.map(Into::into),
            drive_id: None,
            name: name.into(),
            kind: NodeKind::File,
            mime_type: "text/plain".into(),
            size: 100,
            mtime: created,
            ctime: created,
            created_at: created,
            md5: Some(md5.into()),
            revision_id: Some("rev1".into()),
            trashed: false,
            can_edit: true,
            target_remote_id: None,
            web_view_link: None,
            shared_with_me: false,
        }
    }

    #[test]
    fn initializes_reserved_roots() {
        let s = test_store();
        let root_children = s.list_children(ROOT_INODE).unwrap();
        let names: Vec<&str> = root_children.iter().map(|n| n.display_name.as_str()).collect();
        assert!(names.contains(&SHARED_WITH_ME_DIR_NAME));
        assert!(names.contains(&SHARED_DRIVES_DIR_NAME));
        assert_eq!(s.get_node(ROOT_INODE).unwrap().unwrap().remote_id, "root-1");
    }

    #[test]
    fn disambiguates_duplicate_siblings_and_relinks_orphans() {
        let s = test_store();
        // Insert child before parent exists
        let mut child = make_file("c1", Some("folder1"), "notes.txt", 10, "m1");
        let child_dup = make_file("c2", Some("folder1"), "notes.txt", 20, "m2");
        child.size = 42;
        s.upsert_remote_nodes(&[child, child_dup]).unwrap();
        assert!(s.get_node_by_remote_id("c1").unwrap().unwrap().parent_inode.is_none());

        let folder = RemoteNode {
            kind: NodeKind::Folder,
            mime_type: "application/vnd.google-apps.folder".into(),
            size: 0,
            ..make_file("folder1", Some("root-1"), "Docs", 5, "")
        };
        s.upsert_remote_nodes(&[folder]).unwrap();
        assert_eq!(s.relink_orphans().unwrap(), 2);

        let fnode = s.get_node_by_remote_id("folder1").unwrap().unwrap();
        let kids = s.list_children(fnode.inode).unwrap();
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0].display_name, "notes (c2).txt");
        assert_eq!(kids[1].display_name, "notes.txt");
        assert_eq!(s.resolve_path("/Docs/notes.txt").unwrap().unwrap().remote_id, "c1");
    }

    #[test]
    fn detects_conflict_on_dirty_node_upsert() {
        let s = test_store();
        s.upsert_remote_nodes(&[make_file("f1", Some("root-1"), "a.txt", 1, "md5-old")])
            .unwrap();
        let node = s.get_node_by_remote_id("f1").unwrap().unwrap();
        s.mark_dirty(node.inode, 120, 50, Some("md5-local")).unwrap();

        let mut remote_update = make_file("f1", Some("root-1"), "a.txt", 1, "md5-remote");
        remote_update.revision_id = Some("rev2".into());
        let report = s.upsert_remote_nodes(&[remote_update]).unwrap();
        assert_eq!(report.conflicts.len(), 1);
        assert_eq!(report.conflicts[0].remote_md5.as_deref(), Some("md5-remote"));
        // Dirty row must NOT be overwritten
        let after = s.get_node(node.inode).unwrap().unwrap();
        assert!(after.dirty);
        assert_eq!(after.md5.as_deref(), Some("md5-local"));
    }

    #[test]
    fn evictable_chunks_skip_pinned_dirty_and_open() {
        let s = test_store();
        s.upsert_remote_nodes(&[
            make_file("f_cached", Some("root-1"), "cached.bin", 1, "m1"),
            make_file("f_pinned", Some("root-1"), "pinned.bin", 2, "m2"),
            make_file("f_dirty", Some("root-1"), "dirty.bin", 3, "m3"),
            make_file("f_open", Some("root-1"), "open.bin", 4, "m4"),
        ])
        .unwrap();

        let cached = s.get_node_by_remote_id("f_cached").unwrap().unwrap();
        let pinned = s.get_node_by_remote_id("f_pinned").unwrap().unwrap();
        let dirty = s.get_node_by_remote_id("f_dirty").unwrap().unwrap();
        let open = s.get_node_by_remote_id("f_open").unwrap().unwrap();

        s.set_pinned(pinned.inode, true, false).unwrap();
        s.mark_dirty(dirty.inode, 50, 10, Some("ml")).unwrap();

        s.record_chunk(cached.inode, 1, 0, 100, 1).unwrap();
        s.record_chunk(pinned.inode, 1, 0, 100, 2).unwrap();
        s.record_chunk(dirty.inode, 1, 0, 100, 3).unwrap();
        s.record_chunk(open.inode, 1, 0, 100, 4).unwrap();

        let mut exclude = HashSet::new();
        exclude.insert((open.inode, 1));
        let evictable = s.get_evictable_chunks(&exclude, 10).unwrap();
        assert_eq!(evictable.len(), 1);
        assert_eq!(evictable[0].inode, cached.inode);
    }

    #[test]
    fn upload_queue_lifecycle() {
        let s = test_store();
        let local = s
            .create_local_node(ROOT_INODE, "draft.txt", NodeKind::File, "text/plain")
            .unwrap();
        let job_id = s
            .enqueue_upload(local.inode, UploadOpKind::CreateFile, "{}")
            .unwrap();
        let due = s.peek_due_upload(100).unwrap().unwrap();
        assert_eq!(due.id, job_id);
        s.set_upload_uri(job_id, "https://upload/session/1").unwrap();
        s.set_upload_progress(job_id, 512).unwrap();
        s.fail_upload_with_backoff(job_id, 200, "net down").unwrap();
        assert!(s.peek_due_upload(150).unwrap().is_none());
        let retry = s.peek_due_upload(250).unwrap().unwrap();
        assert_eq!(retry.attempts, 1);
        assert_eq!(retry.uploaded_bytes, 512);
        assert_eq!(retry.upload_uri.as_deref(), Some("https://upload/session/1"));
        s.complete_upload(job_id).unwrap();
        assert!(s.list_pending_uploads().unwrap().is_empty());
    }

    #[test]
    fn pending_deletions_and_restore_trashed_node() {
        let s = test_store();
        s.upsert_remote_nodes(&[make_file("del-1", Some("root-1"), "keep.txt", 1, "m1")])
            .unwrap();
        let node = s.get_node_by_remote_id("del-1").unwrap().unwrap();
        s.trash_local_node(node.inode).unwrap();
        assert!(s.resolve_path("/keep.txt").unwrap().is_none());

        let del_id = s
            .insert_pending_deletion(node.inode, "del-1", "/keep.txt", NodeKind::File, 100)
            .unwrap();
        let pending = s.list_pending_deletions().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, del_id);
        assert_eq!(pending[0].local_path, "/keep.txt");

        let restored = s.restore_trashed_node(node.inode).unwrap().unwrap();
        assert!(!restored.trashed);
        assert!(s.resolve_path("/keep.txt").unwrap().is_some());

        s.update_pending_deletion_status(del_id, PendingDeletionStatus::Restored)
            .unwrap();
        assert!(s.list_pending_deletions().unwrap().is_empty());
    }

    #[test]
    fn backup_files_tracking_lifecycle() {
        let s = test_store();
        let row = BackupFileRow {
            backup_id: "docs".into(),
            rel_path: "sub/a.txt".into(),
            inode: 101,
            size: 42,
            mtime: 1000,
            md5: "abc".into(),
            last_seen_at: 2000,
        };
        s.upsert_backup_file(&row).unwrap();
        assert_eq!(s.count_backup_files("docs").unwrap(), 1);
        assert_eq!(
            s.get_backup_file("docs", "sub/a.txt").unwrap(),
            Some(row.clone())
        );

        let updated = BackupFileRow {
            size: 84,
            md5: "def".into(),
            ..row
        };
        s.upsert_backup_file(&updated).unwrap();
        assert_eq!(s.count_backup_files("docs").unwrap(), 1);
        assert_eq!(s.list_backup_files("docs").unwrap()[0].md5, "def");

        s.delete_backup_file("docs", "sub/a.txt").unwrap();
        assert_eq!(s.count_backup_files("docs").unwrap(), 0);

        s.upsert_backup_file(&updated).unwrap();
        s.delete_backup_files_for_backup("docs").unwrap();
        assert_eq!(s.count_backup_files("docs").unwrap(), 0);
    }

    #[test]
    fn cached_bytes_and_search_nodes() {
        let s = test_store();
        s.upsert_remote_nodes(&[
            make_file("s1", Some("root-1"), "Budget_2026.xlsx", 1, "m1"),
            make_file("s2", Some("root-1"), "budget%draft.md", 2, "m2"),
            make_file("s3", Some("root-1"), "notes.txt", 3, "m3"),
        ])
        .unwrap();
        let n1 = s.get_node_by_remote_id("s1").unwrap().unwrap();
        assert_eq!(s.cached_bytes_for_inode(n1.inode, 1).unwrap(), 0);
        s.record_chunk(n1.inode, 1, 0, 512, 10).unwrap();
        s.record_chunk(n1.inode, 1, 1, 256, 10).unwrap();
        assert_eq!(s.cached_bytes_for_inode(n1.inode, 1).unwrap(), 768);
        assert!(s.total_node_count().unwrap() >= 4);

        let hits = s.search_nodes("BUDGET", 10).unwrap();
        assert_eq!(hits.len(), 2);
        // Escapes % and _ literally.
        let pct = s.search_nodes("%draft", 10).unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].remote_id, "s2");
        let under = s.search_nodes("_2026", 10).unwrap();
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].remote_id, "s1");
    }

    #[test]
    fn rewrites_cache_path_prefixes_in_conflicts_and_uploads() {
        let s = test_store();
        s.upsert_remote_nodes(&[make_file("r1", Some("root-1"), "doc.txt", 10, "m1")])
            .unwrap();
        let node = s.get_node_by_remote_id("r1").unwrap().unwrap();
        let old_dir = "/old/cache/accounts/personal";
        let new_dir = "/new/drive/cache/accounts/personal";
        s.insert_conflict(
            node.inode,
            "r1",
            "/doc.txt",
            Some("lm"),
            Some("rm"),
            Some("v1"),
            Some("v2"),
            &format!("{old_dir}/conflicts/1.bin"),
        )
        .unwrap();
        let payload = serde_json::json!({
            "staging_path": format!("{old_dir}/dirty/{}/1.bin", node.inode),
            "total_size": 10,
        })
        .to_string();
        s.enqueue_upload(node.inode, UploadOpKind::UpdateContent, &payload)
            .unwrap();

        let count = s.rewrite_cache_path_prefix(old_dir, new_dir).unwrap();
        assert_eq!(count, 2);

        let conflicts = s.list_open_conflicts().unwrap();
        assert_eq!(conflicts[0].staging_path, format!("{new_dir}/conflicts/1.bin"));
        let jobs = s.list_pending_uploads().unwrap();
        assert!(jobs[0].payload_json.contains(&format!("{new_dir}/dirty/")));
    }
}
