use rusqlite::Connection;

use drivevfs_core::error::{CoreError, CoreResult};

pub const SCHEMA_VERSION: i64 = 1;

pub fn migrate(conn: &Connection) -> CoreResult<()> {
    conn.execute_batch(
        "
        PRAGMA journal_mode = WAL;
        PRAGMA foreign_keys = ON;
        PRAGMA busy_timeout = 5000;
        PRAGMA synchronous = NORMAL;
        ",
    )
    .map_err(db_err)?;

    conn.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS schema_version (
            version INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sync_meta (
            id                INTEGER PRIMARY KEY CHECK (id = 1),
            account_id        TEXT NOT NULL,
            email             TEXT NOT NULL DEFAULT '',
            root_remote_id    TEXT NOT NULL,
            start_page_token  TEXT,
            last_full_sync_at INTEGER,
            last_poll_at      INTEGER,
            quota_limit       INTEGER,
            quota_usage       INTEGER NOT NULL DEFAULT 0,
            next_inode        INTEGER NOT NULL DEFAULT 100
        );

        CREATE TABLE IF NOT EXISTS nodes (
            inode            INTEGER PRIMARY KEY,
            remote_id        TEXT UNIQUE NOT NULL,
            parent_remote_id TEXT,
            parent_inode     INTEGER,
            drive_id         TEXT,
            name             TEXT NOT NULL,
            display_name     TEXT NOT NULL,
            kind             TEXT NOT NULL,
            mime_type        TEXT NOT NULL,
            size             INTEGER NOT NULL DEFAULT 0,
            mtime            INTEGER NOT NULL DEFAULT 0,
            ctime            INTEGER NOT NULL DEFAULT 0,
            created_at       INTEGER NOT NULL DEFAULT 0,
            md5              TEXT,
            revision_id      TEXT,
            generation       INTEGER NOT NULL DEFAULT 1,
            trashed          INTEGER NOT NULL DEFAULT 0,
            read_only        INTEGER NOT NULL DEFAULT 0,
            target_remote_id TEXT,
            web_view_link    TEXT,
            shared_with_me   INTEGER NOT NULL DEFAULT 0,
            local_state      TEXT NOT NULL DEFAULT 'cloud_only',
            pinned           INTEGER NOT NULL DEFAULT 0,
            dirty            INTEGER NOT NULL DEFAULT 0,
            last_accessed_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_nodes_parent_inode
            ON nodes(parent_inode) WHERE trashed = 0;

        CREATE INDEX IF NOT EXISTS idx_nodes_parent_remote
            ON nodes(parent_remote_id) WHERE trashed = 0;

        CREATE INDEX IF NOT EXISTS idx_nodes_drive
            ON nodes(drive_id) WHERE trashed = 0;

        CREATE UNIQUE INDEX IF NOT EXISTS idx_nodes_sibling_name
            ON nodes(parent_inode, display_name)
            WHERE trashed = 0 AND parent_inode IS NOT NULL;

        CREATE TABLE IF NOT EXISTS cache_chunks (
            inode            INTEGER NOT NULL REFERENCES nodes(inode) ON DELETE CASCADE,
            generation       INTEGER NOT NULL,
            chunk_index      INTEGER NOT NULL,
            size             INTEGER NOT NULL,
            last_accessed_at INTEGER NOT NULL,
            PRIMARY KEY (inode, generation, chunk_index)
        );

        CREATE INDEX IF NOT EXISTS idx_cache_chunks_lru
            ON cache_chunks(last_accessed_at);

        CREATE TABLE IF NOT EXISTS upload_queue (
            id             INTEGER PRIMARY KEY AUTOINCREMENT,
            inode          INTEGER NOT NULL,
            op_kind        TEXT NOT NULL,
            payload_json   TEXT NOT NULL,
            upload_uri     TEXT,
            uploaded_bytes INTEGER NOT NULL DEFAULT 0,
            attempts       INTEGER NOT NULL DEFAULT 0,
            next_retry_at  INTEGER NOT NULL DEFAULT 0,
            last_error     TEXT,
            created_at     INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_upload_queue_retry
            ON upload_queue(next_retry_at, id);

        CREATE INDEX IF NOT EXISTS idx_upload_queue_inode
            ON upload_queue(inode);

        CREATE TABLE IF NOT EXISTS conflicts (
            id                 INTEGER PRIMARY KEY AUTOINCREMENT,
            inode              INTEGER NOT NULL,
            remote_id          TEXT NOT NULL,
            local_path         TEXT NOT NULL,
            local_md5          TEXT,
            remote_md5         TEXT,
            base_revision_id   TEXT,
            remote_revision_id TEXT,
            staging_path       TEXT NOT NULL,
            status             TEXT NOT NULL DEFAULT 'open',
            detected_at        INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_conflicts_status
            ON conflicts(status, detected_at);

        CREATE TABLE IF NOT EXISTS pending_deletions (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            inode       INTEGER NOT NULL,
            remote_id   TEXT NOT NULL,
            local_path  TEXT NOT NULL,
            kind        TEXT NOT NULL,
            size        INTEGER NOT NULL DEFAULT 0,
            status      TEXT NOT NULL DEFAULT 'pending',
            detected_at INTEGER NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_pending_deletions_status
            ON pending_deletions(status, detected_at);

        CREATE TABLE IF NOT EXISTS backup_files (
            backup_id    TEXT NOT NULL,
            rel_path     TEXT NOT NULL,
            inode        INTEGER NOT NULL,
            size         INTEGER NOT NULL,
            mtime        INTEGER NOT NULL,
            md5          TEXT NOT NULL,
            last_seen_at INTEGER NOT NULL,
            PRIMARY KEY (backup_id, rel_path)
        );
        ",
    )
    .map_err(db_err)?;

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_version", [], |r| r.get(0))
        .map_err(db_err)?;
    if count == 0 {
        conn.execute(
            "INSERT INTO schema_version(version) VALUES (?1)",
            [SCHEMA_VERSION],
        )
        .map_err(db_err)?;
    }

    Ok(())
}

pub(crate) fn db_err(e: rusqlite::Error) -> CoreError {
    CoreError::Other(format!("sqlite error: {e}"))
}
