use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use chrono::Utc;
use tokio::sync::{Mutex, Notify, Semaphore};
use tracing::debug;
use uuid::Uuid;

use driveway_core::error::{CoreError, CoreResult};
use driveway_core::throttle::BandwidthLimiter;
use driveway_gdrive::GDriveClient;
use driveway_store::{CacheStats, NodeRow, Store};

type ChunkKey = (u64, u64, u64); // (inode, generation, chunk_index)
type InFlightMap = Arc<std::sync::Mutex<HashMap<ChunkKey, Arc<Notify>>>>;
type ReadSeqMap = Arc<std::sync::Mutex<HashMap<(u64, u64), (u64, u32)>>>;

const DEFAULT_READAHEAD_CHUNKS: u64 = 3;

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
    cache_dir: Arc<std::sync::RwLock<PathBuf>>,
    chunk_size: u64,
    readahead_chunks: u64,
    high_watermark: AtomicU64,
    low_watermark: AtomicU64,
    store: Store,
    client: Arc<GDriveClient>,
    open_handles: Arc<Mutex<HashMap<(u64, u64), usize>>>,
    in_flight: InFlightMap,
    read_seq: ReadSeqMap,
    pending_chunk_touches: Arc<std::sync::Mutex<HashMap<ChunkKey, i64>>>,
    pending_node_touches: Arc<std::sync::Mutex<HashMap<u64, i64>>>,
    prefetch_sem: Arc<Semaphore>,
    download_limiter: Arc<BandwidthLimiter>,
}

impl BlockCache {
    pub fn new(
        cache_dir: PathBuf,
        chunk_size: u64,
        high_watermark: u64,
        low_watermark: u64,
        store: Store,
        client: Arc<GDriveClient>,
    ) -> CoreResult<Self> {
        std::fs::create_dir_all(cache_dir.join("chunks"))?;
        std::fs::create_dir_all(cache_dir.join("dirty"))?;
        std::fs::create_dir_all(cache_dir.join("conflicts"))?;
        Ok(Self {
            cache_dir: Arc::new(std::sync::RwLock::new(cache_dir)),
            chunk_size: chunk_size.max(1),
            readahead_chunks: DEFAULT_READAHEAD_CHUNKS,
            high_watermark: AtomicU64::new(high_watermark),
            low_watermark: AtomicU64::new(low_watermark),
            store,
            client,
            open_handles: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(std::sync::Mutex::new(HashMap::new())),
            read_seq: Arc::new(std::sync::Mutex::new(HashMap::new())),
            pending_chunk_touches: Arc::new(std::sync::Mutex::new(HashMap::new())),
            pending_node_touches: Arc::new(std::sync::Mutex::new(HashMap::new())),
            prefetch_sem: Arc::new(Semaphore::new(4)),
            download_limiter: Arc::new(BandwidthLimiter::unlimited()),
        })
    }

    pub fn with_download_limiter(mut self, limiter: Arc<BandwidthLimiter>) -> Self {
        self.download_limiter = limiter;
        self
    }

    pub fn set_download_limit_kbps(&self, kbps: u64) {
        self.download_limiter.set_limit_kbps(kbps);
    }

    pub fn download_limit_kbps(&self) -> u64 {
        self.download_limiter.limit_kbps()
    }

    pub fn with_readahead(mut self, chunks: u64) -> Self {
        self.readahead_chunks = chunks;
        self
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.cache_dir.read().unwrap().clone()
    }

    pub fn set_cache_dir(&self, new_dir: PathBuf) -> CoreResult<()> {
        std::fs::create_dir_all(new_dir.join("chunks"))?;
        std::fs::create_dir_all(new_dir.join("dirty"))?;
        std::fs::create_dir_all(new_dir.join("conflicts"))?;
        *self.cache_dir.write().unwrap() = new_dir;
        Ok(())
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
        self.cache_dir()
            .join("chunks")
            .join((inode % 256).to_string())
            .join(inode.to_string())
            .join(generation.to_string())
            .join(chunk_index.to_string())
    }

    pub fn generation_dir(&self, inode: u64, generation: u64) -> PathBuf {
        self.cache_dir()
            .join("chunks")
            .join((inode % 256).to_string())
            .join(inode.to_string())
            .join(generation.to_string())
    }

    pub fn dirty_staging_path(&self, inode: u64, generation: u64) -> PathBuf {
        self.cache_dir()
            .join("dirty")
            .join(inode.to_string())
            .join(format!("{generation}.bin"))
    }

    pub fn conflict_dir(&self) -> PathBuf {
        self.cache_dir().join("conflicts")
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

    pub async fn read_at(&self, inode: u64, offset: u64, size: u32) -> CoreResult<Bytes> {
        if size == 0 {
            return Ok(Bytes::new());
        }
        let store_lookup = self.store.clone();
        let node = tokio::task::spawn_blocking(move || store_lookup.get_node(inode))
            .await
            .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))??
            .ok_or_else(|| CoreError::NotFound(format!("inode {inode}")))?;

        let staging = self.dirty_staging_path(inode, node.generation);
        if node.dirty || staging.exists() {
            if !staging.exists() {
                return Ok(Bytes::new());
            }
            let sz = size as usize;
            return tokio::task::spawn_blocking(move || read_file_slice(&staging, offset, sz))
                .await
                .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))?;
        }

        if node.size == 0 || offset >= node.size {
            return Ok(Bytes::new());
        }

        let end_exclusive = offset.saturating_add(size as u64).min(node.size);
        let first_chunk = offset / self.chunk_size;
        let last_chunk = (end_exclusive - 1) / self.chunk_size;

        self.ensure_chunks_present(&node, first_chunk, last_chunk)
            .await?;

        let chunk_size = self.chunk_size;
        let cache_dir = Arc::new(self.cache_dir());
        let gen = node.generation;
        let out = tokio::task::spawn_blocking(move || -> CoreResult<Bytes> {
            let mut out = BytesMut::with_capacity((end_exclusive - offset) as usize);
            for chunk_idx in first_chunk..=last_chunk {
                let path = chunk_path_in(&cache_dir, inode, gen, chunk_idx);
                let data = std::fs::read(&path)?;
                let chunk_start_byte = chunk_idx * chunk_size;
                let slice_start = offset.saturating_sub(chunk_start_byte) as usize;
                let slice_end = (end_exclusive - chunk_start_byte)
                    .min(data.len() as u64) as usize;
                if slice_start < slice_end {
                    out.extend_from_slice(&data[slice_start..slice_end]);
                }
            }
            Ok(out.freeze())
        })
        .await
        .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))??;

        let now = Utc::now().timestamp();
        {
            let mut ct = self
                .pending_chunk_touches
                .lock()
                .expect("chunk touches poisoned");
            for chunk_idx in first_chunk..=last_chunk {
                ct.insert((inode, gen, chunk_idx), now);
            }
        }
        {
            let mut nt = self
                .pending_node_touches
                .lock()
                .expect("node touches poisoned");
            nt.insert(inode, now);
        }

        self.maybe_spawn_readahead(&node, first_chunk, last_chunk);
        Ok(out)
    }

    pub async fn flush_touches(&self) -> CoreResult<()> {
        let chunks: Vec<(u64, u64, u64, i64)> = {
            let mut ct = self
                .pending_chunk_touches
                .lock()
                .expect("chunk touches poisoned");
            ct.drain()
                .map(|((ino, gen, idx), ts)| (ino, gen, idx, ts))
                .collect()
        };
        let nodes: Vec<(u64, i64)> = {
            let mut nt = self
                .pending_node_touches
                .lock()
                .expect("node touches poisoned");
            nt.drain().collect()
        };
        if chunks.is_empty() && nodes.is_empty() {
            return Ok(());
        }
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.flush_touches(&chunks, &nodes))
            .await
            .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))?
    }

    fn maybe_spawn_readahead(&self, node: &NodeRow, first_chunk: u64, last_chunk: u64) {
        if self.readahead_chunks == 0 || node.size == 0 || node.is_local_only_id() {
            return;
        }
        let should_prefetch = {
            let mut seq = self.read_seq.lock().expect("read_seq poisoned");
            let entry = seq.entry((node.inode, node.generation)).or_insert((first_chunk, 0));
            let is_seq = entry.1 > 0 && first_chunk == entry.0 + 1;
            if is_seq {
                entry.0 = last_chunk;
                entry.1 = entry.1.saturating_add(1);
                true
            } else {
                entry.0 = last_chunk;
                entry.1 = 1;
                false
            }
        };
        if !should_prefetch {
            return;
        }
        let max_chunk = (node.size - 1) / self.chunk_size;
        let pf_start = last_chunk + 1;
        if pf_start > max_chunk {
            return;
        }
        let pf_end = (pf_start + self.readahead_chunks - 1).min(max_chunk);
        let sem = self.prefetch_sem.clone();
        let Ok(permit) = sem.try_acquire_owned() else {
            return;
        };
        let cache_dir = Arc::new(self.cache_dir());
        let chunk_size = self.chunk_size;
        let store = self.store.clone();
        let client = self.client.clone();
        let in_flight = self.in_flight.clone();
        let node_clone = node.clone();
        let dl_limiter = self.download_limiter.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = ensure_chunks_present_with(
                &cache_dir,
                chunk_size,
                &store,
                &client,
                &dl_limiter,
                &in_flight,
                &node_clone,
                pf_start,
                pf_end,
            )
            .await;
        });
    }

    async fn ensure_chunks_present(
        &self,
        node: &NodeRow,
        first_chunk: u64,
        last_chunk: u64,
    ) -> CoreResult<()> {
        let cache_dir = Arc::new(self.cache_dir());
        ensure_chunks_present_with(
            &cache_dir,
            self.chunk_size,
            &self.store,
            &self.client,
            &self.download_limiter,
            &self.in_flight,
            node,
            first_chunk,
            last_chunk,
        )
        .await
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
        let cache_dir = Arc::new(self.cache_dir());
        let chunk_size = self.chunk_size;
        let gen = node.generation;
        let node_size = node.size;
        let out_path = path.clone();
        tokio::task::spawn_blocking(move || -> CoreResult<()> {
            let tmp = out_path.with_extension(format!("tmp.{}", Uuid::new_v4()));
            {
                let mut out = std::fs::File::create(&tmp)?;
                let last_chunk = (node_size - 1) / chunk_size;
                for idx in 0..=last_chunk {
                    let cpath = chunk_path_in(&cache_dir, inode, gen, idx);
                    let data = std::fs::read(&cpath)?;
                    out.write_all(&data)?;
                }
                out.sync_data()?;
            }
            std::fs::rename(&tmp, &out_path)?;
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))??;
        Ok(path)
    }

    pub async fn write_at(&self, inode: u64, offset: u64, data: &[u8]) -> CoreResult<u64> {
        let path = self.ensure_dirty_staging(inode, false).await?;
        let data_vec = data.to_vec();
        tokio::task::spawn_blocking(move || -> CoreResult<u64> {
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;
            file.seek(SeekFrom::Start(offset))?;
            file.write_all(&data_vec)?;
            Ok(file.metadata()?.len())
        })
        .await
        .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))?
    }

    pub async fn truncate(&self, inode: u64, new_size: u64) -> CoreResult<()> {
        let path = self.ensure_dirty_staging(inode, new_size == 0).await?;
        tokio::task::spawn_blocking(move || -> CoreResult<()> {
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;
            file.set_len(new_size)?;
            Ok(())
        })
        .await
        .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))?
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
        self.flush_touches().await?;
        let high = self.high_watermark();
        let low = self.low_watermark();
        let stats = self.store.cache_stats()?;
        if stats.total_bytes <= high {
            return Ok((0, 0));
        }
        self.prune_to(low).await
    }

    pub async fn prune_to(&self, target_bytes: u64) -> CoreResult<(u64, usize)> {
        self.flush_touches().await?;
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

fn chunk_path_in(cache_dir: &Path, inode: u64, generation: u64, chunk_index: u64) -> PathBuf {
    cache_dir
        .join("chunks")
        .join((inode % 256).to_string())
        .join(inode.to_string())
        .join(generation.to_string())
        .join(chunk_index.to_string())
}

fn has_valid_chunk_in(
    cache_dir: &Path,
    store: &Store,
    inode: u64,
    generation: u64,
    chunk_index: u64,
) -> CoreResult<bool> {
    if !store.has_chunk(inode, generation, chunk_index)? {
        return Ok(false);
    }
    if chunk_path_in(cache_dir, inode, generation, chunk_index).exists() {
        Ok(true)
    } else {
        let _ = store.delete_chunk(inode, generation, chunk_index);
        Ok(false)
    }
}

#[allow(clippy::too_many_arguments)]
async fn ensure_chunks_present_with(
    cache_dir: &Arc<PathBuf>,
    chunk_size: u64,
    store: &Store,
    client: &GDriveClient,
    download_limiter: &BandwidthLimiter,
    in_flight: &InFlightMap,
    node: &NodeRow,
    first_chunk: u64,
    last_chunk: u64,
) -> CoreResult<()> {
    loop {
        let mut owned: Vec<u64> = Vec::new();
        let mut wait_notify = None;

        {
            let mut map = in_flight.lock().expect("in_flight mutex poisoned");
            for idx in first_chunk..=last_chunk {
                if has_valid_chunk_in(cache_dir, store, node.inode, node.generation, idx)? {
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
                in_flight: in_flight.clone(),
                keys: owned
                    .iter()
                    .map(|idx| (node.inode, node.generation, *idx))
                    .collect(),
            };

            let mut i = 0usize;
            while i < owned.len() {
                let run_start = owned[i];
                let mut run_end = run_start;
                while i + 1 < owned.len() && owned[i + 1] == run_end + 1 {
                    i += 1;
                    run_end = owned[i];
                }
                fetch_and_store_run_with(
                    cache_dir,
                    chunk_size,
                    store,
                    client,
                    download_limiter,
                    node,
                    run_start,
                    run_end,
                    &mut guard,
                )
                .await?;
                i += 1;
            }
        }

        if let Some(notified) = wait_notify {
            notified.await;
            continue;
        }

        let mut all_present = true;
        for idx in first_chunk..=last_chunk {
            if !has_valid_chunk_in(cache_dir, store, node.inode, node.generation, idx)? {
                all_present = false;
                break;
            }
        }
        if all_present {
            return Ok(());
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn fetch_and_store_run_with(
    cache_dir: &Arc<PathBuf>,
    chunk_size: u64,
    store: &Store,
    client: &GDriveClient,
    download_limiter: &BandwidthLimiter,
    node: &NodeRow,
    run_start: u64,
    run_end: u64,
    guard: &mut SingleflightGuard,
) -> CoreResult<()> {
    let byte_start = run_start * chunk_size;
    let byte_end_inclusive = ((run_end + 1) * chunk_size)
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

    let payload = client
        .get_range(&node.remote_id, byte_start, byte_end_inclusive)
        .await?;
    download_limiter.acquire(payload.len() as u64).await;

    let now = Utc::now().timestamp();
    let inode = node.inode;
    let gen = node.generation;
    let node_size = node.size;
    let remote_id = node.remote_id.clone();
    let dir_clone = cache_dir.clone();
    let store_clone = store.clone();
    let stored_indices = tokio::task::spawn_blocking(move || -> CoreResult<Vec<u64>> {
        let mut done = Vec::with_capacity((run_end - run_start + 1) as usize);
        for idx in run_start..=run_end {
            let rel_start = ((idx - run_start) * chunk_size) as usize;
            let expected_len = (((idx + 1) * chunk_size).min(node_size) - idx * chunk_size) as usize;
            let rel_end = (rel_start + expected_len).min(payload.len());
            let slice = if rel_start < rel_end {
                &payload[rel_start..rel_end]
            } else {
                return Err(CoreError::Api(format!(
                    "short range response for {remote_id}: got {} bytes, expected chunk {idx}",
                    payload.len()
                )));
            };

            let path = chunk_path_in(&dir_clone, inode, gen, idx);
            atomic_write_file(&path, slice)?;
            store_clone.record_chunk(inode, gen, idx, slice.len() as u64, now)?;
            done.push(idx);
        }
        Ok(done)
    })
    .await
    .map_err(|e| CoreError::Other(format!("blocking task failed: {e}")))??;

    for idx in stored_indices {
        guard.release_one(&(inode, gen, idx));
    }
    Ok(())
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
    use driveway_core::credentials::{CredentialStore, MemoryCredentialStore};
    use driveway_core::model::{NodeKind, OAuthTokens, RemoteNode, ROOT_INODE};
    use driveway_gdrive::{build_http_client_for_url, RetryPolicy, TokenManager};
    use driveway_mock_gdrive::{MockGDriveServer, RecordedRequest};

    fn seed_node(store: &Store, root_id: &str, id: &str, name: &str, size: u64) -> u64 {
        let node = RemoteNode {
            remote_id: id.into(),
            parent_remote_id: Some(root_id.into()),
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

    fn media_requests(srv: &MockGDriveServer) -> Vec<RecordedRequest> {
        srv.recorded_requests()
            .into_iter()
            .filter(|r| {
                r.path.starts_with("/drive/v3/files/")
                    && r.query.as_deref().unwrap_or("").contains("alt=media")
            })
            .collect()
    }

    async fn setup(
        chunk_size: u64,
        delay_ms: u64,
    ) -> (tempfile::TempDir, MockGDriveServer, Store, Arc<BlockCache>) {
        let dir = tempfile::tempdir().unwrap();
        let srv = MockGDriveServer::start().await;
        let root_id = srv.root_id();
        srv.set_range_delay_ms(delay_ms);

        let data: Vec<u8> = (0..(chunk_size * 4)).map(|i| (i % 251) as u8).collect();
        srv.seed_file("f1", &root_id, "f1.bin", data.clone(), true);
        srv.seed_file("f2", &root_id, "f2.bin", data, true);
        srv.seed_file("empty", &root_id, "empty.bin", Vec::new(), true);
        srv.clear_requests();

        let creds = Arc::new(MemoryCredentialStore::new());
        creds
            .save_tokens(
                "acc",
                &OAuthTokens {
                    access_token: "tok".into(),
                    refresh_token: "ref".into(),
                    expires_at: Utc::now().timestamp() + 3600,
                },
            )
            .await
            .unwrap();
        let http = build_http_client_for_url(&srv.base_url()).unwrap();
        let tokens = Arc::new(TokenManager::new(
            http.clone(),
            srv.base_url(),
            "cid".into(),
            None,
            "acc".into(),
            creds,
        ));
        let client = Arc::new(GDriveClient::new(
            http,
            srv.base_url(),
            tokens,
            RetryPolicy::fast_for_tests(),
        ));

        let store = Store::open_in_memory().unwrap();
        store
            .init_roots("acc", "a@b.c", &root_id, false, false)
            .unwrap();
        let cache = Arc::new(
            BlockCache::new(
                dir.path().to_path_buf(),
                chunk_size,
                chunk_size * 10,
                chunk_size * 2,
                store.clone(),
                client,
            )
            .unwrap(),
        );
        (dir, srv, store, cache)
    }

    #[tokio::test]
    async fn partial_read_fetches_only_touched_chunk_and_caches() {
        let (_dir, srv, store, cache) = setup(1024, 0).await;
        let ino = seed_node(&store, &srv.root_id(), "f1", "big.bin", 4096);

        let slice = cache.read_at(ino, 1024 + 10, 32).await.unwrap();
        assert_eq!(slice.len(), 32);
        assert_eq!(slice[0], ((1024 + 10) % 251) as u8);
        let reqs = media_requests(&srv);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].path, "/drive/v3/files/f1");
        assert_eq!(reqs[0].range.as_deref(), Some("bytes=1024-2047"));

        // Second read hits cache
        let slice2 = cache.read_at(ino, 1024 + 50, 16).await.unwrap();
        assert_eq!(slice2.len(), 16);
        assert_eq!(media_requests(&srv).len(), 1);
    }

    #[tokio::test]
    async fn empty_file_read_issues_zero_requests() {
        let (_dir, srv, store, cache) = setup(1024, 0).await;
        let ino = seed_node(&store, &srv.root_id(), "empty", "zero.bin", 0);
        let res = cache.read_at(ino, 0, 100).await.unwrap();
        assert!(res.is_empty());
        assert!(media_requests(&srv).is_empty());
    }

    #[tokio::test]
    async fn concurrent_reads_singleflight_one_range_call() {
        let (_dir, srv, store, cache) = setup(1024, 40).await;
        let ino = seed_node(&store, &srv.root_id(), "f1", "shared.bin", 4096);

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let c = cache.clone();
            tasks.push(tokio::spawn(async move { c.read_at(ino, 100, 200).await.unwrap() }));
        }
        for t in tasks {
            let bytes = t.await.unwrap();
            assert_eq!(bytes.len(), 200);
        }
        assert_eq!(media_requests(&srv).len(), 1);
    }

    #[tokio::test]
    async fn dirty_write_truncate_and_eviction_protection() {
        let (_dir, srv, store, cache) = setup(1024, 0).await;
        let ino_cached = seed_node(&store, &srv.root_id(), "f1", "cached.bin", 4096);
        let ino_pinned = seed_node(&store, &srv.root_id(), "f2", "pinned.bin", 4096);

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

    #[tokio::test]
    async fn sequential_reads_prefetch_ahead_chunks() {
        let (_dir, srv, store, cache) = setup(1024, 0).await;
        let ino = seed_node(&store, &srv.root_id(), "f1", "stream.bin", 4096);

        // First read of chunk 0 fetches only chunk 0 (no premature prefetch).
        cache.read_at(ino, 0, 1024).await.unwrap();
        assert_eq!(media_requests(&srv).len(), 1);

        // Sequential read of chunk 1 triggers background prefetch for chunks 2..=3.
        cache.read_at(ino, 1024, 1024).await.unwrap();
        for _ in 0..40 {
            if store.list_chunks_for_inode(ino, 1).unwrap().len() == 4 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(store.list_chunks_for_inode(ino, 1).unwrap().len(), 4);
        let reqs_after_prefetch = media_requests(&srv).len();

        // Reading prefetched chunks 2 and 3 hits local disk with zero extra HTTP calls.
        let c2 = cache.read_at(ino, 2048, 1024).await.unwrap();
        let c3 = cache.read_at(ino, 3072, 1024).await.unwrap();
        assert_eq!(c2.len(), 1024);
        assert_eq!(c3.len(), 1024);
        assert_eq!(media_requests(&srv).len(), reqs_after_prefetch);
    }

    #[tokio::test]
    async fn debounced_touches_flush_before_lru_eviction() {
        let (_dir, srv, store, cache) = setup(1024, 0).await;
        let ino1 = seed_node(&store, &srv.root_id(), "f1", "old.bin", 4096);
        let ino2 = seed_node(&store, &srv.root_id(), "f2", "new.bin", 4096);

        cache.read_at(ino1, 0, 1024).await.unwrap();
        cache.read_at(ino2, 0, 1024).await.unwrap();
        // Force older access timestamp on ino1 via pending flush and refresh ino2.
        cache
            .pending_chunk_touches
            .lock()
            .unwrap()
            .insert((ino1, 1, 0), 100);
        cache
            .pending_chunk_touches
            .lock()
            .unwrap()
            .insert((ino2, 1, 0), 200);

        let (freed, count) = cache.prune_to(1024).await.unwrap();
        assert_eq!(freed, 1024);
        assert_eq!(count, 1);
        assert!(store.list_chunks_for_inode(ino1, 1).unwrap().is_empty());
        assert_eq!(store.list_chunks_for_inode(ino2, 1).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn relocates_cache_dir_and_reads_from_new_location() {
        let (old_dir, srv, store, cache) = setup(1024, 0).await;
        let new_dir = tempfile::tempdir().unwrap();
        let ino = seed_node(&store, &srv.root_id(), "f1", "move.bin", 4096);

        let before = cache.read_at(ino, 0, 1024).await.unwrap();
        assert_eq!(media_requests(&srv).len(), 1);

        driveway_core::config::move_dir_contents(old_dir.path(), new_dir.path()).unwrap();
        cache.set_cache_dir(new_dir.path().to_path_buf()).unwrap();
        assert_eq!(cache.cache_dir(), new_dir.path());

        let after = cache.read_at(ino, 0, 1024).await.unwrap();
        assert_eq!(after, before);
        assert_eq!(media_requests(&srv).len(), 1);
    }
}
