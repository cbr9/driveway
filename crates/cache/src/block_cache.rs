use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use chrono::Utc;
use tokio::sync::{Mutex, Notify};
use tracing::debug;
use uuid::Uuid;

use drivevfs_core::error::{CoreError, CoreResult};
use drivevfs_core::provider::CloudProvider;
use drivevfs_store::{CacheStats, NodeRow, Store};

type ChunkKey = (u64, u64, u64); // (inode, generation, chunk_index)

struct SingleflightGuard {
    in_flight: Arc<std::sync::Mutex<HashMap<ChunkKey, Arc<Notify>>>>,
    keys: Vec<ChunkKey>,
}

impl SingleflightGuard {
    fn release_one(&mut self, key: &ChunkKey) {
        if let Some(pos) = self.keys.iter().position(|k| k == key) {
            self.keys.remove(pos);
            let mut guard = self.in_flight.lock().expect("in_flight mutex poisoned");
            if let Some(n) = guard.remove(key) {
                n.notify_waiters();
            }
        }
    }
}

impl Drop for SingleflightGuard {
    fn drop(&mut self) {
        if self.keys.is_empty() {
            return;
        }
        let mut guard = self.in_flight.lock().expect("in_flight mutex poisoned");
        for k in self.keys.drain(..) {
            if let Some(n) = guard.remove(&k) {
                n.notify_waiters();
            }
        }
    }
}

pub struct BlockCache {
    cache_dir: PathBuf,
    chunk_size: u64,
    high_watermark: AtomicU64,
    low_watermark: AtomicU64,
    store: Store,
    provider: Arc<dyn CloudProvider>,
    open_handles: Arc<Mutex<HashMap<(u64, u64), usize>>>,
    in_flight: Arc<std::sync::Mutex<HashMap<ChunkKey, Arc<Notify>>>>,
}

impl BlockCache {
    pub fn new(
        cache_dir: PathBuf,
        chunk_size: u64,
        high_watermark: u64,
        low_watermark: u64,
        store: Store,
        provider: Arc<dyn CloudProvider>,
    ) -> CoreResult<Self> {
        std::fs::create_dir_all(cache_dir.join("chunks"))?;
        std::fs::create_dir_all(cache_dir.join("dirty"))?;
        std::fs::create_dir_all(cache_dir.join("conflicts"))?;
        Ok(Self {
            cache_dir,
            chunk_size: chunk_size.max(1),
            high_watermark: AtomicU64::new(high_watermark),
            low_watermark: AtomicU64::new(low_watermark),
            store,
            provider,
            open_handles: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(std::sync::Mutex::new(HashMap::new())),
        })
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    pub fn chunk_size(&self) -> u64 {
        self.chunk_size
    }

    pub fn high_watermark(&self) -> u64 {
        self.high_watermark.load(Ordering::Relaxed)
    }

    pub fn low_watermark(&self) -> u64 {
        self.low_watermark.load(Ordering::Relaxed)
    }

    pub fn set_watermarks(&self, high: u64, low: u64) -> CoreResult<()> {
        if low > high {
            return Err(CoreError::InvalidConfig(
                "low watermark must be <= high watermark".into(),
            ));
        }
        self.high_watermark.store(high, Ordering::Relaxed);
        self.low_watermark.store(low, Ordering::Relaxed);
        Ok(())
    }

    pub fn chunk_path(&self, inode: u64, generation: u64, chunk_index: u64) -> PathBuf {
        self.cache_dir
            .join("chunks")
            .join((inode % 256).to_string())
            .join(inode.to_string())
            .join(generation.to_string())
            .join(chunk_index.to_string())
    }

    pub fn generation_dir(&self, inode: u64, generation: u64) -> PathBuf {
        self.cache_dir
            .join("chunks")
            .join((inode % 256).to_string())
            .join(inode.to_string())
            .join(generation.to_string())
    }

    pub fn dirty_staging_path(&self, inode: u64, generation: u64) -> PathBuf {
        self.cache_dir
            .join("dirty")
            .join(inode.to_string())
            .join(format!("{generation}.bin"))
    }

    pub fn conflict_dir(&self) -> PathBuf {
        self.cache_dir.join("conflicts")
    }

    pub async fn acquire_handle(&self, inode: u64, generation: u64) {
        let mut map = self.open_handles.lock().await;
        *map.entry((inode, generation)).or_insert(0) += 1;
    }

    pub async fn release_handle(&self, inode: u64, generation: u64) {
        let mut map = self.open_handles.lock().await;
        if let Some(count) = map.get_mut(&(inode, generation)) {
            if *count <= 1 {
                map.remove(&(inode, generation));
            } else {
                *count -= 1;
            }
        }
    }

    pub async fn open_generations_snapshot(&self) -> HashSet<(u64, u64)> {
        self.open_handles.lock().await.keys().copied().collect()
    }

    fn has_valid_chunk(&self, inode: u64, generation: u64, chunk_index: u64) -> CoreResult<bool> {
        if !self.store.has_chunk(inode, generation, chunk_index)? {
            return Ok(false);
        }
        if self.chunk_path(inode, generation, chunk_index).exists() {
            Ok(true)
        } else {
            let _ = self.store.delete_chunk(inode, generation, chunk_index);
            Ok(false)
        }
    }

    pub async fn read_at(&self, inode: u64, offset: u64, size: u32) -> CoreResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        let node = self
            .store
            .get_node(inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;

        let staging = self.dirty_staging_path(inode, node.generation);
        if node.dirty || staging.exists() {
            if !staging.exists() {
                return Ok(Bytes::new());
            }
            return read_file_slice(&staging, offset, size as usize);
        }

        if node.size == 0 || offset >= node.size {
            return Ok(Bytes::new());
        }

        let end_exclusive = offset.saturating_add(size as u64).min(node.size);
        let first_chunk = offset / self.chunk_size;
        let last_chunk = (end_exclusive - 1) / self.chunk_size;

        self.ensure_chunks_present(&node, first_chunk, last_chunk)
            .await?;

        let now = Utc::now().timestamp();
        let mut out = BytesMut::with_capacity((end_exclusive - offset) as usize);
        for chunk_idx in first_chunk..=last_chunk {
            let path = self.chunk_path(inode, node.generation, chunk_idx);
            let data = std::fs::read(&path)?;
            let chunk_start_byte = chunk_idx * self.chunk_size;
            let slice_start = offset.saturating_sub(chunk_start_byte) as usize;
            let slice_end = (end_exclusive - chunk_start_byte)
                .min(data.len() as u64) as usize;
            if slice_start < slice_end {
                out.extend_from_slice(&data[slice_start..slice_end]);
            }
            let _ = self
                .store
                .touch_chunk(inode, node.generation, chunk_idx, now);
        }
        let _ = self.store.touch_node(inode, now);
        Ok(out.freeze())
    }

    async fn ensure_chunks_present(
        &self,
        node: &NodeRow,
        first_chunk: u64,
        last_chunk: u64,
    ) -> CoreResult<()> {
        loop {
            let mut owned: Vec<u64> = Vec::new();
            let mut wait_notify = None;

            {
                let mut map = self.in_flight.lock().expect("in_flight mutex poisoned");
                for idx in first_chunk..=last_chunk {
                    if self.has_valid_chunk(node.inode, node.generation, idx)? {
                        continue;
                    }
                    let key = (node.inode, node.generation, idx);
                    if let Some(existing) = map.get(&key) {
                        wait_notify = Some(existing.clone().notified_owned());
                        break;
                    }
                    map.insert(key, Arc::new(Notify::new()));
                    owned.push(idx);
                }
            }

            if !owned.is_empty() {
                let mut guard = SingleflightGuard {
                    in_flight: self.in_flight.clone(),
                    keys: owned
                        .iter()
                        .map(|idx| (node.inode, node.generation, *idx))
                        .collect(),
                };

                // Group owned chunk indices into contiguous ranges and fetch each in a single HTTP Range call.
                let mut i = 0usize;
                while i < owned.len() {
                    let run_start = owned[i];
                    let mut run_end = run_start;
                    while i + 1 < owned.len() && owned[i + 1] == run_end + 1 {
                        i += 1;
                        run_end = owned[i];
                    }
                    self.fetch_and_store_run(node, run_start, run_end, &mut guard)
                        .await?;
                    i += 1;
                }
            }

            if let Some(notified) = wait_notify {
                notified.await;
                continue;
            }

            // Re-verify all chunks exist; loop if any vanished or raced.
            let mut all_present = true;
            for idx in first_chunk..=last_chunk {
                if !self.has_valid_chunk(node.inode, node.generation, idx)? {
                    all_present = false;
                    break;
                }
            }
            if all_present {
                return Ok(());
            }
        }
    }

    async fn fetch_and_store_run(
        &self,
        node: &NodeRow,
        run_start: u64,
        run_end: u64,
        guard: &mut SingleflightGuard,
    ) -> CoreResult<()> {
        let byte_start = run_start * self.chunk_size;
        let byte_end_inclusive = ((run_end + 1) * self.chunk_size)
            .min(node.size)
            .saturating_sub(1);

        debug!(
            inode = node.inode,
            remote_id = %node.remote_id,
            run_start,
            run_end,
            byte_start,
            byte_end_inclusive,
            "fetching range"
        );

        let payload = self
            .provider
            .get_range(&node.remote_id, byte_start, byte_end_inclusive)
            .await?;

        let now = Utc::now().timestamp();
        for idx in run_start..=run_end {
            let rel_start = ((idx - run_start) * self.chunk_size) as usize;
            let expected_len = (((idx + 1) * self.chunk_size).min(node.size)
                - idx * self.chunk_size) as usize;
            let rel_end = (rel_start + expected_len).min(payload.len());
            let slice = if rel_start < rel_end {
                &payload[rel_start..rel_end]
            } else {
                return Err(CoreError::Provider(format!(
                    "short range response for {}: got {} bytes, expected chunk {idx}",
                    node.remote_id,
                    payload.len()
                )));
            };

            let path = self.chunk_path(node.inode, node.generation, idx);
            atomic_write_file(&path, slice)?;
            self.store
                .record_chunk(node.inode, node.generation, idx, slice.len() as u64, now)?;
            guard.release_one(&(node.inode, node.generation, idx));
        }

        Ok(())
    }

    pub async fn ensure_dirty_staging(
        &self,
        inode: u64,
        truncate_empty: bool,
    ) -> CoreResult<PathBuf> {
        let node = self
            .store
            .get_node(inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        let path = self.dirty_staging_path(inode, node.generation);
        if path.exists() {
            return Ok(path);
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        if truncate_empty || node.size == 0 || node.is_local_only_id() {
            std::fs::File::create(&path)?;
            return Ok(path);
        }

        // Hydrate full remote content so partial writes preserve untouched bytes.
        self.hydrate_inode(inode, |_, _| {}).await?;
        let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4()));
        {
            let mut out = std::fs::File::create(&tmp)?;
            let last_chunk = (node.size - 1) / self.chunk_size;
            for idx in 0..=last_chunk {
                let cpath = self.chunk_path(inode, node.generation, idx);
                let data = std::fs::read(&cpath)?;
                out.write_all(&data)?;
            }
            out.sync_data()?;
        }
        std::fs::rename(&tmp, &path)?;
        Ok(path)
    }

    pub async fn write_at(&self, inode: u64, offset: u64, data: &[u8]) -> CoreResult<u64> {
        let path = self.ensure_dirty_staging(inode, false).await?;
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)?;
        let len = file.metadata()?.len();
        Ok(len)
    }

    pub async fn truncate(&self, inode: u64, new_size: u64) -> CoreResult<()> {
        let path = self.ensure_dirty_staging(inode, new_size == 0).await?;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.set_len(new_size)?;
        Ok(())
    }

    pub fn finalize_dirty(&self, inode: u64) -> CoreResult<(u64, String, PathBuf)> {
        let node = self
            .store
            .get_node(inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        let path = self.dirty_staging_path(inode, node.generation);
        if !path.exists() {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::File::create(&path)?;
        }
        let mut file = std::fs::File::open(&path)?;
        file.sync_data()?;
        let (size, md5_hex) = compute_file_md5(&mut file)?;
        Ok((size, md5_hex, path))
    }

    pub fn snapshot_dirty_for_conflict(&self, inode: u64) -> CoreResult<PathBuf> {
        let node = self
            .store
            .get_node(inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        let staging = self.dirty_staging_path(inode, node.generation);
        std::fs::create_dir_all(self.conflict_dir())?;
        let backup = self
            .conflict_dir()
            .join(format!("{inode}_{}.bin", Utc::now().timestamp_millis()));
        if staging.exists() {
            std::fs::copy(&staging, &backup)?;
        } else {
            std::fs::File::create(&backup)?;
        }
        Ok(backup)
    }

    pub fn remove_dirty_staging(&self, inode: u64, generation: u64) {
        let p = self.dirty_staging_path(inode, generation);
        let _ = std::fs::remove_file(p);
    }

    pub fn promote_staging_to_chunks(
        &self,
        inode: u64,
        old_gen: u64,
        new_gen: u64,
        staging_path: &Path,
    ) -> CoreResult<()> {
        if !staging_path.exists() {
            return Ok(());
        }
        let mut file = std::fs::File::open(staging_path)?;
        let mut buf = vec![0u8; self.chunk_size as usize];
        let mut chunk_idx = 0u64;
        let now = Utc::now().timestamp();
        loop {
            let mut filled = 0usize;
            while filled < buf.len() {
                let n = file.read(&mut buf[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            let cpath = self.chunk_path(inode, new_gen, chunk_idx);
            atomic_write_file(&cpath, &buf[..filled])?;
            self.store
                .record_chunk(inode, new_gen, chunk_idx, filled as u64, now)?;
            chunk_idx += 1;
        }
        let default_staging = self.dirty_staging_path(inode, old_gen);
        if staging_path == default_staging {
            let _ = std::fs::remove_file(staging_path);
        }
        Ok(())
    }

    pub async fn hydrate_inode<F>(&self, inode: u64, mut on_progress: F) -> CoreResult<()>
    where
        F: FnMut(u64, u64),
    {
        let node = self
            .store
            .get_node(inode)?
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;
        if node.size == 0 {
            on_progress(0, 0);
            return Ok(());
        }
        let last_chunk = (node.size - 1) / self.chunk_size;
        let max_batch = 4u64;
        let mut start = 0u64;
        while start <= last_chunk {
            let end = (start + max_batch - 1).min(last_chunk);
            self.ensure_chunks_present(&node, start, end).await?;
            let done = ((end + 1) * self.chunk_size).min(node.size);
            on_progress(done, node.size);
            start = end + 1;
        }
        Ok(())
    }

    pub async fn sweep_stale_generations(&self, inode: u64, keep_gen: u64) -> CoreResult<()> {
        let open = self.open_generations_snapshot().await;
        let stale_gens = self.store.delete_stale_generations(inode, keep_gen)?;
        for gen in stale_gens {
            if open.contains(&(inode, gen)) {
                continue;
            }
            let dir = self.generation_dir(inode, gen);
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(())
    }

    pub fn stats(&self) -> CoreResult<CacheStats> {
        self.store.cache_stats()
    }

    pub async fn evict_if_needed(&self) -> CoreResult<(u64, usize)> {
        let high = self.high_watermark();
        let low = self.low_watermark();
        let stats = self.store.cache_stats()?;
        if stats.total_bytes <= high {
            return Ok((0, 0));
        }
        self.prune_to(low).await
    }

    pub async fn prune_to(&self, target_bytes: u64) -> CoreResult<(u64, usize)> {
        let open = self.open_generations_snapshot().await;
        let mut stats = self.store.cache_stats()?;
        let mut freed_bytes = 0u64;
        let mut removed_chunks = 0usize;

        while stats.total_bytes > target_bytes {
            let candidates = self.store.get_evictable_chunks(&open, 128)?;
            if candidates.is_empty() {
                break;
            }
            let mut progressed = false;
            for chunk in candidates {
                if stats.total_bytes <= target_bytes {
                    break;
                }
                let path = self.chunk_path(chunk.inode, chunk.generation, chunk.chunk_index);
                let _ = std::fs::remove_file(&path);
                self.store
                    .delete_chunk(chunk.inode, chunk.generation, chunk.chunk_index)?;
                stats.total_bytes = stats.total_bytes.saturating_sub(chunk.size);
                freed_bytes += chunk.size;
                removed_chunks += 1;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }

        Ok((freed_bytes, removed_chunks))
    }
}

fn atomic_write_file(path: &Path, data: &[u8]) -> CoreResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4()));
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_data()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn read_file_slice(path: &Path, offset: u64, size: usize) -> CoreResult<Bytes> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if offset >= len {
        return Ok(Bytes::new());
    }
    file.seek(SeekFrom::Start(offset))?;
    let to_read = (len - offset).min(size as u64) as usize;
    let mut buf = vec![0u8; to_read];
    let mut read_total = 0usize;
    while read_total < to_read {
        let n = file.read(&mut buf[read_total..])?;
        if n == 0 {
            break;
        }
        read_total += n;
    }
    buf.truncate(read_total);
    Ok(Bytes::from(buf))
}

pub fn compute_file_md5(file: &mut std::fs::File) -> CoreResult<(u64, String)> {
    file.seek(SeekFrom::Start(0))?;
    let mut ctx = md5::Context::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.consume(&buf[..n]);
        total += n as u64;
    }
    Ok((total, format!("{:x}", ctx.compute())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use drivevfs_core::model::{
        AccountInfo, ChangeListPage, FileListPage, NodeKind, RemoteNode, ResumableUploadInit,
        SharedDrive, UploadChunkResult, UploadSession, ROOT_INODE,
    };

    struct FakeProvider {
        files: HashMap<String, Vec<u8>>,
        ranges: Arc<Mutex<Vec<(String, u64, u64)>>>,
        delay_ms: u64,
    }

    #[async_trait]
    impl CloudProvider for FakeProvider {
        async fn get_about(&self) -> CoreResult<AccountInfo> {
            unimplemented!()
        }
        async fn list_shared_drives(&self) -> CoreResult<Vec<SharedDrive>> {
            unimplemented!()
        }
        async fn fetch_start_page_token(&self) -> CoreResult<String> {
            unimplemented!()
        }
        async fn list_all_files(&self, _: Option<&str>) -> CoreResult<FileListPage> {
            unimplemented!()
        }
        async fn list_changes(&self, _: &str) -> CoreResult<ChangeListPage> {
            unimplemented!()
        }
        async fn get_metadata(&self, _: &str) -> CoreResult<RemoteNode> {
            unimplemented!()
        }
        async fn get_range(&self, id: &str, start: u64, end_inclusive: u64) -> CoreResult<Bytes> {
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            self.ranges
                .lock()
                .await
                .push((id.to_string(), start, end_inclusive));
            let data = self.files.get(id).expect("missing fake file");
            Ok(Bytes::copy_from_slice(
                &data[start as usize..=end_inclusive as usize],
            ))
        }
        async fn create_folder(&self, _: &str, _: &str) -> CoreResult<RemoteNode> {
            unimplemented!()
        }
        async fn start_resumable_upload(&self, _: &ResumableUploadInit) -> CoreResult<UploadSession> {
            unimplemented!()
        }
        async fn upload_chunk(
            &self,
            _: &UploadSession,
            _: u64,
            _: u64,
            _: Bytes,
        ) -> CoreResult<UploadChunkResult> {
            unimplemented!()
        }
        async fn query_upload_offset(&self, _: &UploadSession, _: u64) -> CoreResult<UploadChunkResult> {
            unimplemented!()
        }
        async fn rename_or_move(
            &self,
            _: &str,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&str>,
        ) -> CoreResult<RemoteNode> {
            unimplemented!()
        }
        async fn trash_file(&self, _: &str) -> CoreResult<()> {
            unimplemented!()
        }
    }

    fn seed_node(store: &Store, id: &str, name: &str, size: u64) -> u64 {
        let node = RemoteNode {
            remote_id: id.into(),
            parent_remote_id: Some("root".into()),
            drive_id: None,
            name: name.into(),
            kind: NodeKind::File,
            mime_type: "application/octet-stream".into(),
            size,
            mtime: 1,
            ctime: 1,
            created_at: 1,
            md5: Some("md5".into()),
            revision_id: Some("r1".into()),
            trashed: false,
            can_edit: true,
            target_remote_id: None,
            web_view_link: None,
            shared_with_me: false,
        };
        store.upsert_remote_nodes(&[node]).unwrap();
        store.get_node_by_remote_id(id).unwrap().unwrap().inode
    }

    type RangeLog = Arc<Mutex<Vec<(String, u64, u64)>>>;

    fn setup(chunk_size: u64, delay_ms: u64) -> (tempfile::TempDir, Store, Arc<BlockCache>, RangeLog) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        store.init_roots("acc", "a@b.c", "root", false, false).unwrap();

        let mut files = HashMap::new();
        let data: Vec<u8> = (0..(chunk_size * 4)).map(|i| (i % 251) as u8).collect();
        files.insert("f1".into(), data.clone());
        files.insert("f2".into(), data);
        files.insert("empty".into(), Vec::new());

        let ranges = Arc::new(Mutex::new(Vec::new()));
        let provider = Arc::new(FakeProvider {
            files,
            ranges: ranges.clone(),
            delay_ms,
        });
        let cache = Arc::new(
            BlockCache::new(
                dir.path().to_path_buf(),
                chunk_size,
                chunk_size * 10,
                chunk_size * 2,
                store.clone(),
                provider,
            )
            .unwrap(),
        );
        (dir, store, cache, ranges)
    }

    #[tokio::test]
    async fn partial_read_fetches_only_touched_chunk_and_caches() {
        let (_dir, store, cache, ranges) = setup(1024, 0);
        let ino = seed_node(&store, "f1", "big.bin", 4096);

        let slice = cache.read_at(ino, 1024 + 10, 32).await.unwrap();
        assert_eq!(slice.len(), 32);
        assert_eq!(slice[0], ((1024 + 10) % 251) as u8);
        assert_eq!(ranges.lock().await.as_slice(), &[("f1".into(), 1024, 2047)]);

        // Second read hits cache
        let slice2 = cache.read_at(ino, 1024 + 50, 16).await.unwrap();
        assert_eq!(slice2.len(), 16);
        assert_eq!(ranges.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn empty_file_read_issues_zero_requests() {
        let (_dir, store, cache, ranges) = setup(1024, 0);
        let ino = seed_node(&store, "empty", "zero.bin", 0);
        let res = cache.read_at(ino, 0, 100).await.unwrap();
        assert!(res.is_empty());
        assert!(ranges.lock().await.is_empty());
    }

    #[tokio::test]
    async fn concurrent_reads_singleflight_one_range_call() {
        let (_dir, store, cache, ranges) = setup(1024, 40);
        let ino = seed_node(&store, "f1", "shared.bin", 4096);

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let c = cache.clone();
            tasks.push(tokio::spawn(async move { c.read_at(ino, 100, 200).await.unwrap() }));
        }
        for t in tasks {
            let bytes = t.await.unwrap();
            assert_eq!(bytes.len(), 200);
        }
        assert_eq!(ranges.lock().await.len(), 1);
    }

    #[tokio::test]
    async fn dirty_write_truncate_and_eviction_protection() {
        let (_dir, store, cache, _ranges) = setup(1024, 0);
        let ino_cached = seed_node(&store, "f1", "cached.bin", 4096);
        let ino_pinned = seed_node(&store, "f2", "pinned.bin", 4096);

        cache.read_at(ino_cached, 0, 2048).await.unwrap();
        store.set_pinned(ino_pinned, true, false).unwrap();
        cache.read_at(ino_pinned, 0, 2048).await.unwrap();

        let local = store
            .create_local_node(ROOT_INODE, "local.txt", NodeKind::File, "text/plain")
            .unwrap();
        cache.write_at(local.inode, 0, b"hello world!").await.unwrap();
        cache.truncate(local.inode, 5).await.unwrap();
        let (sz, md5_hex, _) = cache.finalize_dirty(local.inode).unwrap();
        assert_eq!(sz, 5);
        assert_eq!(md5_hex, format!("{:x}", md5::compute(b"hello")));
        assert_eq!(
            cache.read_at(local.inode, 0, 10).await.unwrap().as_ref(),
            b"hello"
        );

        let (freed, count) = cache.prune_to(0).await.unwrap();
        assert_eq!(freed, 2048);
        assert_eq!(count, 2);
        // Pinned chunks survive eviction
        let pinned_chunks = store.list_chunks_for_inode(ino_pinned, 1).unwrap();
        assert_eq!(pinned_chunks.len(), 2);
    }
}
