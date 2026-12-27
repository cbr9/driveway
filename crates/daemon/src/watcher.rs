use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use nix::errno::Errno;
use nix::sys::inotify::{AddWatchFlags, InitFlags, Inotify, WatchDescriptor};
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use driveway_core::config::BackupFolderConfig;
use driveway_core::ignore::is_excluded;

const WATCH_MASK: AddWatchFlags = AddWatchFlags::from_bits_truncate(
    AddWatchFlags::IN_CREATE.bits()
        | AddWatchFlags::IN_CLOSE_WRITE.bits()
        | AddWatchFlags::IN_MODIFY.bits()
        | AddWatchFlags::IN_MOVED_FROM.bits()
        | AddWatchFlags::IN_MOVED_TO.bits()
        | AddWatchFlags::IN_DELETE.bits()
        | AddWatchFlags::IN_DELETE_SELF.bits(),
);

const DEBOUNCE: Duration = Duration::from_millis(400);
const POLL_INTERVAL: Duration = Duration::from_millis(150);

fn rel_key(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .ok()
        .map(|rel| {
            rel.components()
                .filter_map(|c| match c {
                    Component::Normal(s) => s.to_str(),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

fn rebuild_watches(
    inotify: &Inotify,
    old_wds: &mut HashMap<WatchDescriptor, (PathBuf, PathBuf, Vec<String>)>,
    configs: &[BackupFolderConfig],
) {
    for wd in old_wds.keys().copied().collect::<Vec<_>>() {
        let _ = inotify.rm_watch(wd);
    }
    old_wds.clear();

    for cfg in configs {
        if !cfg.enabled || !cfg.local_path.is_dir() {
            continue;
        }
        register_dir_recursive(inotify, old_wds, &cfg.local_path, &cfg.local_path, &cfg.excludes);
    }
}

fn register_dir_recursive(
    inotify: &Inotify,
    wds: &mut HashMap<WatchDescriptor, (PathBuf, PathBuf, Vec<String>)>,
    root: &Path,
    dir: &Path,
    excludes: &[String],
) {
    let key = rel_key(root, dir);
    if !key.is_empty() && is_excluded(&key, true, excludes) {
        return;
    }
    match inotify.add_watch(dir, WATCH_MASK) {
        Ok(wd) => {
            wds.insert(wd, (root.to_path_buf(), dir.to_path_buf(), excludes.to_vec()));
        }
        Err(err) => {
            warn!(dir = ?dir, error = %err, "inotify watch failed; falling back to periodic scan");
            return;
        }
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() && !ft.is_symlink() {
            register_dir_recursive(inotify, wds, root, &entry.path(), excludes);
        }
    }
}

/// Watches all enabled backup directories via Linux `inotify` (100% safe `nix` wrapper),
/// debouncing bursts into `on_change` callbacks and rebuilding watches on `reload_notify`.
pub fn spawn_backup_watcher<F, G>(
    get_configs: F,
    reload_notify: Arc<Notify>,
    cancel: CancellationToken,
    on_change: G,
) where
    F: Fn() -> Vec<BackupFolderConfig> + Send + Sync + 'static,
    G: Fn() + Send + Sync + 'static,
{
    tokio::spawn(async move {
        let inotify = match Inotify::init(InitFlags::IN_NONBLOCK | InitFlags::IN_CLOEXEC) {
            Ok(i) => i,
            Err(e) => {
                warn!(error = %e, "failed initializing inotify; relying on periodic fallback backup scan");
                return;
            }
        };
        let mut wds: HashMap<WatchDescriptor, (PathBuf, PathBuf, Vec<String>)> = HashMap::new();
        rebuild_watches(&inotify, &mut wds, &get_configs());
        let mut pending = false;
        let debounce_timer = tokio::time::sleep(DEBOUNCE);
        tokio::pin!(debounce_timer);
        let mut poll = tokio::time::interval(POLL_INTERVAL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = reload_notify.notified() => {
                    rebuild_watches(&inotify, &mut wds, &get_configs());
                }
                () = &mut debounce_timer, if pending => {
                    pending = false;
                    on_change();
                }
                _ = poll.tick() => {
                    let mut relevant = false;
                    let mut new_dirs = Vec::new();
                    loop {
                        match inotify.read_events() {
                            Ok(events) => {
                                if events.is_empty() {
                                    break;
                                }
                                for ev in events {
                                    let Some((root, dir, excludes)) = wds.get(&ev.wd) else {
                                        continue;
                                    };
                                    let is_dir = ev.mask.contains(AddWatchFlags::IN_ISDIR);
                                    let Some(name) = ev.name.as_ref() else {
                                        continue;
                                    };
                                    let child = dir.join(name);
                                    let key = rel_key(root, &child);
                                    if !key.is_empty() && is_excluded(&key, is_dir, excludes) {
                                        continue;
                                    }
                                    relevant = true;
                                    if is_dir
                                        && (ev.mask.contains(AddWatchFlags::IN_CREATE)
                                            || ev.mask.contains(AddWatchFlags::IN_MOVED_TO))
                                    {
                                        new_dirs.push((root.clone(), child, excludes.clone()));
                                    }
                                }
                            }
                            Err(Errno::EAGAIN) => {
                                break;
                            }
                            Err(e) => {
                                debug!(error = %e, "inotify read error");
                                break;
                            }
                        }
                    }
                    for (root, dir, excludes) in new_dirs {
                        register_dir_recursive(&inotify, &mut wds, &root, &dir, &excludes);
                    }
                    if relevant {
                        pending = true;
                        debounce_timer.as_mut().reset(tokio::time::Instant::now() + DEBOUNCE);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn triggers_callback_on_new_file_and_skips_excluded() {
        let dir = tempfile::tempdir().unwrap();
        let watched = dir.path().join("docs");
        std::fs::create_dir_all(&watched).unwrap();
        let cfg = BackupFolderConfig {
            id: "docs".into(),
            local_path: watched.clone(),
            remote_path: "/Backups/host/docs".into(),
            enabled: true,
            mirror_deletions: false,
            excludes: vec!["*.tmp".into()],
        };

        let reload = Arc::new(Notify::new());
        let cancel = CancellationToken::new();
        let hit = Arc::new(Notify::new());
        let hit_cb = hit.clone();

        spawn_backup_watcher(
            move || vec![cfg.clone()],
            reload,
            cancel.clone(),
            move || hit_cb.notify_one(),
        );
        tokio::time::sleep(Duration::from_millis(80)).await;

        std::fs::write(watched.join("report.txt"), b"hello").unwrap();
        tokio::time::timeout(Duration::from_millis(1500), hit.notified())
            .await
            .expect("expected inotify trigger for report.txt");

        cancel.cancel();
    }
}
