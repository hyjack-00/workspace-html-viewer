use crate::config::{load_config, save_config, ViewerConfig};
use crate::ignore_rules::{write_ignore_text, IgnoreMatcher};
use crate::scanner::{
    load_disk_cache, now_ms, save_disk_cache, scan_html_files_with_pool, CachedSubtree,
    DiskSnapshot, HtmlEntry, ScanMode,
};
use arc_swap::ArcSwap;
use bytes::Bytes;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::Serialize;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tracing::{debug, info, warn};

/// Run a full reconciliation scan every 6 hours (or on-demand via Full Rescan)
/// to catch deep edits in >24h-old cold subtrees without thrashing disk I/O.
const FULL_RECONCILE_INTERVAL_MS: i64 = 6 * 3600 * 1000;

/// Pre-serialized, pre-compressed immutable snapshot served lock-free by HTTP handlers.
pub struct HttpSnapshot {
    pub etag: String,
    pub json_raw: Bytes,
    pub json_gzip: Bytes,
    pub entries: Vec<HtmlEntry>,
    pub scanned_at_ms: Option<i64>,
    pub scan_duration_ms: u64,
    pub scanning: bool,
    pub ignore_text: String,
}

#[derive(Serialize)]
struct ApiIndexPayload<'a> {
    root: &'a str,
    host: &'a str,
    port: u16,
    generation: u64,
    scanned_at_ms: Option<i64>,
    scan_duration_ms: u64,
    scanning: bool,
    total_files: usize,
    /// Compact tuple array: [rel_path, size, mtime_sec]
    files: Vec<(&'a str, u64, i64)>,
    config: &'a ViewerConfig,
    ignore_text: &'a str,
}

pub struct IndexManager {
    pub root: PathBuf,
    pub state_dir: PathBuf,
    pub host_label: String,
    pub port_label: u16,
    pub scan_threads: usize,
    scan_pool: Option<rayon::ThreadPool>,
    snapshot: ArcSwap<HttpSnapshot>,
    generation: AtomicU64,
    ignore_epoch: AtomicU64,
    last_ignore_hash: AtomicU64,
    scanning: AtomicBool,
    rescan_pending: AtomicBool,
    full_rescan_pending: AtomicBool,
    last_full_scan_ms: AtomicU64,
    rescan_notify: Notify,
    subtree_cache: Mutex<HashMap<String, CachedSubtree>>,
    config_lock: Mutex<ViewerConfig>,
    ignore_lock: Mutex<()>,
    publish_lock: Mutex<()>,
}

impl IndexManager {
    pub fn new(
        root: PathBuf,
        state_dir: PathBuf,
        host_label: String,
        port_label: u16,
        scan_threads: usize,
    ) -> Arc<Self> {
        let canonical_root = std::fs::canonicalize(&root).unwrap_or(root);
        let config = load_config(&state_dir, &canonical_root);
        let (matcher, ignore_text) = IgnoreMatcher::from_root(&canonical_root);

        let (initial_entries, initial_cache, scanned_at_ms, scan_duration_ms, has_cache) =
            match load_disk_cache(&state_dir, &canonical_root, matcher.content_hash) {
                Some(disk) => {
                    info!(
                        "loaded {} cached entries ({} cached subtrees) from disk in <5ms",
                        disk.entries.len(),
                        disk.subtree_cache.len()
                    );
                    (
                        disk.entries,
                        disk.subtree_cache,
                        Some(disk.scanned_at_ms),
                        disk.scan_duration_ms,
                        true,
                    )
                }
                None => (Vec::new(), HashMap::new(), None, 0, false),
            };

        let initial_snap = Self::build_http_snapshot(
            &canonical_root,
            &host_label,
            port_label,
            1,
            initial_entries,
            scanned_at_ms,
            scan_duration_ms,
            false,
            ignore_text,
            config.clone(),
        );

        let last_full = if has_cache {
            scanned_at_ms.unwrap_or(0).max(0) as u64
        } else {
            0
        };

        let scan_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(scan_threads.max(1))
            .thread_name(|i| format!("html-scan-{i}"))
            .build()
            .ok();

        Arc::new(Self {
            root: canonical_root,
            state_dir,
            host_label,
            port_label,
            scan_threads,
            scan_pool,
            snapshot: ArcSwap::from_pointee(initial_snap),
            generation: AtomicU64::new(1),
            ignore_epoch: AtomicU64::new(1),
            last_ignore_hash: AtomicU64::new(matcher.content_hash),
            scanning: AtomicBool::new(false),
            rescan_pending: AtomicBool::new(false),
            full_rescan_pending: AtomicBool::new(!has_cache),
            last_full_scan_ms: AtomicU64::new(last_full),
            rescan_notify: Notify::new(),
            subtree_cache: Mutex::new(initial_cache),
            config_lock: Mutex::new(config),
            ignore_lock: Mutex::new(()),
            publish_lock: Mutex::new(()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_http_snapshot(
        root: &PathBuf,
        host: &str,
        port: u16,
        generation: u64,
        entries: Vec<HtmlEntry>,
        scanned_at_ms: Option<i64>,
        scan_duration_ms: u64,
        scanning: bool,
        ignore_text: String,
        config: ViewerConfig,
    ) -> HttpSnapshot {
        let root_str = root.to_string_lossy();
        let files: Vec<(&str, u64, i64)> = entries
            .iter()
            .map(|e| (e.rel_path.as_str(), e.size, e.mtime))
            .collect();

        let payload = ApiIndexPayload {
            root: &root_str,
            host,
            port,
            generation,
            scanned_at_ms,
            scan_duration_ms,
            scanning,
            total_files: entries.len(),
            files,
            config: &config,
            ignore_text: &ignore_text,
        };

        let raw_vec = serde_json::to_vec(&payload).unwrap_or_default();
        let mut gz = GzEncoder::new(Vec::with_capacity(raw_vec.len() / 4), Compression::fast());
        let _ = gz.write_all(&raw_vec);
        let gz_vec = gz.finish().unwrap_or_default();

        let etag = format!(
            "\"g{}-n{}-{}\"",
            generation,
            entries.len(),
            if scanning { 1 } else { 0 }
        );

        HttpSnapshot {
            etag,
            json_raw: Bytes::from(raw_vec),
            json_gzip: Bytes::from(gz_vec),
            entries,
            scanned_at_ms,
            scan_duration_ms,
            scanning,
            ignore_text,
        }
    }

    pub fn load_snapshot(&self) -> Arc<HttpSnapshot> {
        self.snapshot.load_full()
    }

    pub fn current_files(&self) -> Vec<HtmlEntry> {
        self.snapshot.load().entries.clone()
    }

    fn publish_snapshot(
        &self,
        entries: Vec<HtmlEntry>,
        scanned_at_ms: Option<i64>,
        scan_duration_ms: u64,
        scanning: bool,
        ignore_text: String,
        config: ViewerConfig,
    ) {
        let gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let snap = Self::build_http_snapshot(
            &self.root,
            &self.host_label,
            self.port_label,
            gen,
            entries,
            scanned_at_ms,
            scan_duration_ms,
            scanning,
            ignore_text,
            config,
        );
        self.snapshot.store(Arc::new(snap));
    }

    /// Trigger a single-flight background rescan. Coalesces concurrent triggers.
    pub fn request_rescan(&self, full: bool) {
        if full {
            self.full_rescan_pending.store(true, Ordering::Release);
        }
        self.rescan_pending.store(true, Ordering::Release);
        self.rescan_notify.notify_one();
    }

    /// Perform one synchronous scan (runs inside blocking threadpool in async contexts).
    pub fn scan_blocking(&self) {
        let epoch_before = self.ignore_epoch.load(Ordering::Acquire);
        self.scanning.store(true, Ordering::Release);

        let (matcher, ignore_text) = IgnoreMatcher::from_root(&self.root);
        let matcher_arc = Arc::new(matcher);
        let ignore_hash = matcher_arc.content_hash;
        let prev_ignore_hash = self.last_ignore_hash.load(Ordering::Acquire);
        let ignore_changed_on_disk = ignore_hash != prev_ignore_hash;

        let prev_cache = self.subtree_cache.lock().unwrap().clone();
        let now = now_ms();
        let last_full = self.last_full_scan_ms.load(Ordering::Acquire) as i64;
        let force_full = self.full_rescan_pending.swap(false, Ordering::AcqRel);
        let mode = if force_full
            || ignore_changed_on_disk
            || prev_cache.is_empty()
            || (now - last_full) >= FULL_RECONCILE_INTERVAL_MS
        {
            ScanMode::Full
        } else {
            ScanMode::Incremental
        };

        // Only broadcast intermediate `scanning: true` state for Full scans or empty initial snapshots;
        // fast incremental scans (<10ms) avoid redundant JSON/gzip work and UI flicker.
        if mode == ScanMode::Full || self.snapshot.load().entries.is_empty() {
            let _pub = self.publish_lock.lock().unwrap();
            let cur = self.snapshot.load_full();
            let cfg = self.config_lock.lock().unwrap().clone();
            self.publish_snapshot(
                cur.entries.clone(),
                cur.scanned_at_ms,
                cur.scan_duration_ms,
                true,
                cur.ignore_text.clone(),
                cfg,
            );
        }

        let out = scan_html_files_with_pool(
            &self.root,
            Arc::clone(&matcher_arc),
            self.scan_pool.as_ref(),
            self.scan_threads,
            mode,
            &prev_cache,
        );
        let scanned_at = now_ms();

        // Serialize epoch check, cache update, and snapshot publish so concurrent
        // update_ignore / update_config can never be overwritten with stale data.
        let disk_snap: Option<DiskSnapshot> = {
            let _pub = self.publish_lock.lock().unwrap();
            if self.ignore_epoch.load(Ordering::Acquire) != epoch_before {
                if mode == ScanMode::Full {
                    self.full_rescan_pending.store(true, Ordering::Release);
                }
                self.rescan_pending.store(true, Ordering::Release);
                self.scanning.store(false, Ordering::Release);
                return;
            }

            self.last_ignore_hash.store(ignore_hash, Ordering::Release);
            if mode == ScanMode::Full {
                self.last_full_scan_ms
                    .store(scanned_at.max(0) as u64, Ordering::Release);
            }

            let cur = self.snapshot.load_full();
            let unchanged = mode == ScanMode::Incremental
                && !cur.scanning
                && cur.scanned_at_ms.is_some()
                && out.entries == cur.entries
                && ignore_text == cur.ignore_text
                && out.subtree_cache.len() == prev_cache.len();

            {
                let mut guard = self.subtree_cache.lock().unwrap();
                *guard = out.subtree_cache.clone();
            }

            self.scanning.store(false, Ordering::Release);

            if unchanged {
                debug!(
                    "scan(Incremental) unchanged ({} files, {}ms, dirs_walked={}, subtrees_cached={})",
                    out.entries.len(),
                    out.duration_ms,
                    out.dirs_walked,
                    out.subtrees_cached
                );
                None
            } else {
                let cfg = self.config_lock.lock().unwrap().clone();
                info!(
                    "scan({:?}) found {} HTML files in {}ms (dirs_walked={}, subtrees_cached={})",
                    mode,
                    out.entries.len(),
                    out.duration_ms,
                    out.dirs_walked,
                    out.subtrees_cached
                );
                self.publish_snapshot(
                    out.entries.clone(),
                    Some(scanned_at),
                    out.duration_ms,
                    false,
                    ignore_text,
                    cfg,
                );

                Some(DiskSnapshot {
                    schema_version: crate::scanner::CACHE_SCHEMA_VERSION,
                    root: self.root.to_string_lossy().to_string(),
                    ignore_hash,
                    scanned_at_ms: scanned_at,
                    scan_duration_ms: out.duration_ms,
                    entries: out.entries,
                    subtree_cache: out.subtree_cache,
                })
            }
        };

        if let Some(snap) = disk_snap {
            if let Err(err) = save_disk_cache(&self.state_dir, &snap) {
                warn!("failed to write disk cache: {err}");
            }
        }
    }

    /// Update `.viewerignore`, immediately filter in-memory snapshot (<1ms),
    /// Atomically append a single ignore rule under `ignore_lock` (prevents lost-update races).
    pub fn append_ignore_rule(&self, rule: &str) -> std::io::Result<(usize, String)> {
        let _guard = self.ignore_lock.lock().unwrap();
        let trimmed = rule.trim();
        let cur_text = self.snapshot.load().ignore_text.clone();
        let next_text = if trimmed.is_empty() {
            cur_text
        } else if cur_text.ends_with('\n') || cur_text.is_empty() {
            format!("{cur_text}{trimmed}\n")
        } else {
            format!("{cur_text}\n{trimmed}\n")
        };
        let remaining = self.update_ignore_locked(&next_text)?;
        Ok((remaining, next_text))
    }

    /// and schedule a background rescan (full if rules may have been removed, incremental if strictly added).
    pub fn update_ignore(&self, new_text: &str) -> std::io::Result<usize> {
        let _guard = self.ignore_lock.lock().unwrap();
        self.update_ignore_locked(new_text)
    }

    fn update_ignore_locked(&self, new_text: &str) -> std::io::Result<usize> {
        let normalized = new_text.replace("\r\n", "\n");
        let matcher = IgnoreMatcher::from_text(&normalized);

        let (remaining, is_strictly_narrowing) = {
            let _pub = self.publish_lock.lock().unwrap();
            let cur = self.snapshot.load_full();
            let old_text = cur.ignore_text.clone();
            write_ignore_text(&self.root, &normalized)?;
            self.ignore_epoch.fetch_add(1, Ordering::AcqRel);
            self.last_ignore_hash
                .store(matcher.content_hash, Ordering::Release);

            let filtered: Vec<HtmlEntry> = cur
                .entries
                .iter()
                .filter(|e| !matcher.is_ignored(&e.rel_path))
                .cloned()
                .collect();
            let remaining = filtered.len();
            let cfg = self.config_lock.lock().unwrap().clone();

            let old_lines: Vec<&str> = old_text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            let new_lines: Vec<&str> = normalized
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .collect();
            let is_strictly_narrowing = old_lines.iter().all(|l| new_lines.contains(l));

            self.publish_snapshot(
                filtered,
                cur.scanned_at_ms,
                cur.scan_duration_ms,
                true,
                normalized,
                cfg,
            );
            (remaining, is_strictly_narrowing)
        };

        self.request_rescan(!is_strictly_narrowing);
        Ok(remaining)
    }

    /// Update persisted ViewerConfig (collapsed_dirs, max_tree_depth, sort).
    pub fn update_config<F>(&self, mutate: F) -> std::io::Result<ViewerConfig>
    where
        F: FnOnce(&mut ViewerConfig),
    {
        let _pub = self.publish_lock.lock().unwrap();
        let cfg = {
            let mut guard = self.config_lock.lock().unwrap();
            let mut next = guard.clone();
            mutate(&mut next);
            next.normalize();
            save_config(&self.state_dir, &next)?;
            *guard = next.clone();
            next
        };

        let cur = self.snapshot.load_full();
        self.publish_snapshot(
            cur.entries.clone(),
            cur.scanned_at_ms,
            cur.scan_duration_ms,
            cur.scanning,
            cur.ignore_text.clone(),
            cfg.clone(),
        );
        Ok(cfg)
    }

    /// Background single-flight scanner loop.
    pub fn spawn_scanner_loop(self: &Arc<Self>, interval_secs: f64) {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            // Immediate initial scan on startup (non-blocking for HTTP bind).
            mgr.rescan_pending.store(true, Ordering::Release);
            let interval = std::time::Duration::from_secs_f64(interval_secs.max(1.0));

            loop {
                if mgr.rescan_pending.swap(false, Ordering::AcqRel) {
                    let m = Arc::clone(&mgr);
                    let _ = tokio::task::spawn_blocking(move || m.scan_blocking()).await;
                    if mgr.rescan_pending.load(Ordering::Acquire) {
                        continue;
                    }
                }

                tokio::select! {
                    _ = mgr.rescan_notify.notified() => {},
                    _ = tokio::time::sleep(interval) => {
                        mgr.rescan_pending.store(true, Ordering::Release);
                    }
                }
            }
        });
    }
}
