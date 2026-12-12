use crate::ignore_rules::IgnoreMatcher;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;

pub const CACHE_SCHEMA_VERSION: u32 = 2;

/// Subtrees at depth >= 2 whose own mtime is older than this threshold (in seconds)
/// are served from the subtree cache during fast incremental rescans.
const COLD_SUBTREE_AGE_SECS: i64 = 24 * 3600;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HtmlEntry {
    pub rel_path: String,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedSubtree {
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub entries: Vec<HtmlEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskSnapshot {
    pub schema_version: u32,
    pub root: String,
    pub ignore_hash: u64,
    pub scanned_at_ms: i64,
    pub scan_duration_ms: u64,
    pub entries: Vec<HtmlEntry>,
    /// Subtree cache keyed by directory relative path (depth 2..=3) for O(1) cold-subtree skipping.
    #[serde(default)]
    pub subtree_cache: HashMap<String, CachedSubtree>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    /// Full traversal of all non-ignored directories; rebuilds subtree_cache completely.
    Full,
    /// Fast incremental scan: skips unchanged cold subtrees (depth >= 2, mtime > 24h old)
    /// using cached HTML entries, and re-stats known HTML files for in-place updates.
    Incremental,
}

pub struct ScanOutput {
    pub entries: Vec<HtmlEntry>,
    pub subtree_cache: HashMap<String, CachedSubtree>,
    pub duration_ms: u64,
    pub dirs_walked: usize,
    pub subtrees_cached: usize,
}

#[derive(Default)]
struct WalkAccum {
    entries: Vec<HtmlEntry>,
    cache: HashMap<String, CachedSubtree>,
    dirs_walked: usize,
    subtrees_cached: usize,
}

impl WalkAccum {
    fn merge(&mut self, mut other: WalkAccum) {
        self.entries.append(&mut other.entries);
        self.cache.extend(other.cache);
        self.dirs_walked += other.dirs_walked;
        self.subtrees_cached += other.subtrees_cached;
    }
}

#[inline]
pub fn is_html_filename(name: &str) -> bool {
    let bytes = name.as_bytes();
    let len = bytes.len();
    if len >= 5 && bytes[len - 5..].eq_ignore_ascii_case(b".html") {
        return true;
    }
    if len >= 4 && bytes[len - 4..].eq_ignore_ascii_case(b".htm") {
        return true;
    }
    false
}

fn system_time_parts(t: SystemTime) -> (i64, u32) {
    t.duration_since(UNIX_EPOCH)
        .map(|d| (d.as_secs() as i64, d.subsec_nanos()))
        .unwrap_or((0, 0))
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn try_reuse_cold_subtree(
    rel_dir: &str,
    dir_mtime: Option<(i64, u32)>,
    canonical_root: &Path,
    matcher: &IgnoreMatcher,
    mode: ScanMode,
    now_s: i64,
    prev_cache: &HashMap<String, CachedSubtree>,
    accum: &mut WalkAccum,
) -> bool {
    if mode != ScanMode::Incremental {
        return false;
    }
    let (Some((ms, mn)), Some(cached)) = (dir_mtime, prev_cache.get(rel_dir)) else {
        return false;
    };
    if cached.mtime_secs != ms
        || cached.mtime_nanos != mn
        || (now_s - ms) < COLD_SUBTREE_AGE_SECS
    {
        return false;
    }

    let mut refreshed = Vec::with_capacity(cached.entries.len());
    for e in &cached.entries {
        if matcher.is_ignored(&e.rel_path) {
            continue;
        }
        let full = canonical_root.join(&e.rel_path);
        let sym_meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if sym_meta.file_type().is_symlink() {
            match fs::canonicalize(&full) {
                Ok(target) if target.starts_with(canonical_root) => {}
                _ => continue,
            }
        }
        if let Ok(meta) = fs::metadata(&full) {
            if meta.is_file() {
                let (fm, _) = meta
                    .modified()
                    .map(system_time_parts)
                    .unwrap_or((e.mtime, 0));
                refreshed.push(HtmlEntry {
                    rel_path: e.rel_path.clone(),
                    size: meta.len(),
                    mtime: fm,
                });
            }
        }
    }

    accum.entries.extend(refreshed.iter().cloned());
    accum.subtrees_cached += 1;
    accum.cache.insert(
        rel_dir.to_string(),
        CachedSubtree {
            mtime_secs: ms,
            mtime_nanos: mn,
            entries: refreshed,
        },
    );
    true
}

#[cfg(target_os = "linux")]
mod linux_fast {
    use super::*;
    use std::cell::RefCell;
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::RawFd;

    const GETDENTS_BUF_SIZE: usize = 32 * 1024;

    thread_local! {
        static GETDENTS_BUF: RefCell<Vec<u8>> = RefCell::new(vec![0u8; GETDENTS_BUF_SIZE]);
    }

    struct OwnedDirFd(RawFd);

    impl Drop for OwnedDirFd {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe {
                    libc::close(self.0);
                }
            }
        }
    }

    fn open_dir_at(parent_fd: RawFd, name_cstr: &CStr) -> Option<OwnedDirFd> {
        let fd = unsafe {
            libc::openat(
                parent_fd,
                name_cstr.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            None
        } else {
            Some(OwnedDirFd(fd))
        }
    }

    fn fstatat_mtime_and_mode(
        parent_fd: RawFd,
        name_cstr: &CStr,
        follow_symlinks: bool,
    ) -> Option<(libc::stat, i64, u32)> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let flags = if follow_symlinks {
            0
        } else {
            libc::AT_SYMLINK_NOFOLLOW
        };
        let rc = unsafe { libc::fstatat(parent_fd, name_cstr.as_ptr(), &mut st, flags) };
        if rc != 0 {
            return None;
        }
        Some((st, st.st_mtime as i64, st.st_mtime_nsec as u32))
    }

    fn fstat_fd_mtime(fd: RawFd) -> Option<(i64, u32)> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstat(fd, &mut st) };
        if rc != 0 {
            return None;
        }
        Some((st.st_mtime as i64, st.st_mtime_nsec as u32))
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_fd(
        dir_fd: RawFd,
        rel_dir: &str,
        depth: usize,
        canonical_root: &Path,
        matcher: &IgnoreMatcher,
        mode: ScanMode,
        now_s: i64,
        prev_cache: &HashMap<String, CachedSubtree>,
        accum: &mut WalkAccum,
    ) {
        let track_subtree = depth == 2 || depth == 3;
        let dir_mtime = if track_subtree {
            fstat_fd_mtime(dir_fd)
        } else {
            None
        };

        if track_subtree
            && try_reuse_cold_subtree(
                rel_dir,
                dir_mtime,
                canonical_root,
                matcher,
                mode,
                now_s,
                prev_cache,
                accum,
            )
        {
            return;
        }

        accum.dirs_walked += 1;
        let start_len = accum.entries.len();

        let mut subdirs: Vec<(CString, String)> = Vec::new();

        GETDENTS_BUF.with(|cell| {
            let mut buf = cell.borrow_mut();
            loop {
                let nread = unsafe {
                    libc::syscall(
                        libc::SYS_getdents64,
                        dir_fd,
                        buf.as_mut_ptr() as *mut libc::c_void,
                        buf.len(),
                    )
                };
                if nread <= 0 {
                    break;
                }
                let nread = nread as usize;
                let mut offset = 0usize;

                while offset + 19 < nread {
                    let d_reclen = u16::from_ne_bytes([buf[offset + 16], buf[offset + 17]]) as usize;
                    if d_reclen < 20 || offset + d_reclen > nread {
                        break;
                    }
                    let d_type = buf[offset + 18];
                    let name_slice = &buf[offset + 19..offset + d_reclen];
                    let nul_pos = match name_slice.iter().position(|&b| b == 0) {
                        Some(p) => p,
                        None => {
                            offset += d_reclen;
                            continue;
                        }
                    };
                    let name_bytes = &name_slice[..nul_pos];
                    offset += d_reclen;

                    if name_bytes == b"." || name_bytes == b".." || name_bytes.is_empty() {
                        continue;
                    }

                    let name_str = match std::str::from_utf8(name_bytes) {
                        Ok(s) => s,
                        Err(_) => continue,
                    };
                    // SAFETY: name_slice[..=nul_pos] has no interior NULs and ends with NUL.
                    let name_cstr = unsafe {
                        CStr::from_bytes_with_nul_unchecked(&name_slice[..=nul_pos])
                    };

                    let (is_dir, is_symlink) = if d_type == libc::DT_DIR {
                        (true, false)
                    } else if d_type == libc::DT_LNK {
                        (false, true)
                    } else if d_type == libc::DT_UNKNOWN {
                        fstatat_mtime_and_mode(dir_fd, name_cstr, false)
                            .map(|(st, _, _)| {
                                let fmt = st.st_mode & libc::S_IFMT;
                                (fmt == libc::S_IFDIR, fmt == libc::S_IFLNK)
                            })
                            .unwrap_or((false, false))
                    } else {
                        (false, false)
                    };

                    if is_dir {
                        let child_rel = if rel_dir.is_empty() {
                            name_str.to_string()
                        } else {
                            let mut s = String::with_capacity(rel_dir.len() + 1 + name_str.len());
                            s.push_str(rel_dir);
                            s.push('/');
                            s.push_str(name_str);
                            s
                        };
                        if matcher.should_prune_dir(name_str, &child_rel) {
                            continue;
                        }
                        subdirs.push((name_cstr.to_owned(), child_rel));
                        continue;
                    }

                    // Fast-reject >99.9% of non-HTML regular files & symlinks with ZERO syscalls & ZERO allocs!
                    if !is_html_filename(name_str) {
                        continue;
                    }

                    let child_rel = if rel_dir.is_empty() {
                        name_str.to_string()
                    } else {
                        let mut s = String::with_capacity(rel_dir.len() + 1 + name_str.len());
                        s.push_str(rel_dir);
                        s.push('/');
                        s.push_str(name_str);
                        s
                    };
                    if matcher.is_ignored(&child_rel) {
                        continue;
                    }

                    if is_symlink {
                        let full = canonical_root.join(&child_rel);
                        match fs::canonicalize(&full) {
                            Ok(target) if target.starts_with(canonical_root) => {}
                            _ => continue,
                        }
                    }

                    if let Some((st, mtime, _)) = fstatat_mtime_and_mode(dir_fd, name_cstr, true) {
                        if (st.st_mode & libc::S_IFMT) == libc::S_IFREG {
                            accum.entries.push(HtmlEntry {
                                rel_path: child_rel,
                                size: st.st_size as u64,
                                mtime,
                            });
                        }
                    }
                }
            }
        });

        if depth <= 2 && subdirs.len() > 1 {
            let partials: Vec<WalkAccum> = subdirs
                .into_par_iter()
                .map(|(cname, sub_rel)| {
                    let mut local = WalkAccum::default();
                    if let Some(child_fd) = open_dir_at(dir_fd, &cname) {
                        walk_fd(
                            child_fd.0,
                            &sub_rel,
                            depth + 1,
                            canonical_root,
                            matcher,
                            mode,
                            now_s,
                            prev_cache,
                            &mut local,
                        );
                    }
                    local
                })
                .collect();
            for p in partials {
                accum.merge(p);
            }
        } else {
            for (cname, sub_rel) in subdirs {
                if let Some(child_fd) = open_dir_at(dir_fd, &cname) {
                    walk_fd(
                        child_fd.0,
                        &sub_rel,
                        depth + 1,
                        canonical_root,
                        matcher,
                        mode,
                        now_s,
                        prev_cache,
                        accum,
                    );
                }
            }
        }

        if track_subtree {
            if let Some((ms, mn)) = dir_mtime {
                let subtree_entries = accum.entries[start_len..].to_vec();
                accum.cache.insert(
                    rel_dir.to_string(),
                    CachedSubtree {
                        mtime_secs: ms,
                        mtime_nanos: mn,
                        entries: subtree_entries,
                    },
                );
            }
        }
    }

    pub fn walk_root(
        canonical_root: &Path,
        matcher: &IgnoreMatcher,
        mode: ScanMode,
        now_s: i64,
        prev_cache: &HashMap<String, CachedSubtree>,
    ) -> WalkAccum {
        let mut accum = WalkAccum::default();
        let Ok(root_cstr) = CString::new(canonical_root.as_os_str().as_bytes()) else {
            return accum;
        };
        let Some(root_fd) = open_dir_at(libc::AT_FDCWD, &root_cstr) else {
            return accum;
        };
        walk_fd(
            root_fd.0,
            "",
            0,
            canonical_root,
            matcher,
            mode,
            now_s,
            prev_cache,
            &mut accum,
        );
        accum
    }
}

#[cfg(not(target_os = "linux"))]
mod portable_walk {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn walk_dir_recursive(
        abs_dir: &Path,
        rel_dir: &str,
        depth: usize,
        canonical_root: &Path,
        matcher: &IgnoreMatcher,
        mode: ScanMode,
        now_s: i64,
        prev_cache: &HashMap<String, CachedSubtree>,
        accum: &mut WalkAccum,
    ) {
        let track_subtree = depth == 2 || depth == 3;
        let dir_mtime = if track_subtree {
            fs::symlink_metadata(abs_dir)
                .ok()
                .and_then(|m| m.modified().ok())
                .map(system_time_parts)
        } else {
            None
        };

        if track_subtree
            && try_reuse_cold_subtree(
                rel_dir,
                dir_mtime,
                canonical_root,
                matcher,
                mode,
                now_s,
                prev_cache,
                accum,
            )
        {
            return;
        }

        accum.dirs_walked += 1;
        let read_dir = match fs::read_dir(abs_dir) {
            Ok(rd) => rd,
            Err(_) => return,
        };

        let start_len = accum.entries.len();
        let mut subdirs: Vec<(PathBuf, String)> = Vec::new();

        for entry_res in read_dir {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            let os_name = entry.file_name();
            let name = match os_name.to_str() {
                Some(s) => s,
                None => continue,
            };
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };

            if ft.is_dir() {
                let child_rel = if rel_dir.is_empty() {
                    name.to_string()
                } else {
                    format!("{rel_dir}/{name}")
                };
                if matcher.should_prune_dir(name, &child_rel) {
                    continue;
                }
                subdirs.push((entry.path(), child_rel));
                continue;
            }

            if !is_html_filename(name) {
                continue;
            }
            let child_rel = if rel_dir.is_empty() {
                name.to_string()
            } else {
                format!("{rel_dir}/{name}")
            };
            if matcher.is_ignored(&child_rel) {
                continue;
            }

            let path = entry.path();
            if ft.is_symlink() {
                match fs::canonicalize(&path) {
                    Ok(target) if target.starts_with(canonical_root) => {}
                    _ => continue,
                }
            }
            if let Ok(meta) = fs::metadata(&path) {
                if meta.is_file() {
                    let (mtime, _) = meta.modified().map(system_time_parts).unwrap_or((0, 0));
                    accum.entries.push(HtmlEntry {
                        rel_path: child_rel,
                        size: meta.len(),
                        mtime,
                    });
                }
            }
        }

        if depth <= 2 && subdirs.len() > 1 {
            let partials: Vec<WalkAccum> = subdirs
                .into_par_iter()
                .map(|(sub_abs, sub_rel)| {
                    let mut local = WalkAccum::default();
                    walk_dir_recursive(
                        &sub_abs,
                        &sub_rel,
                        depth + 1,
                        canonical_root,
                        matcher,
                        mode,
                        now_s,
                        prev_cache,
                        &mut local,
                    );
                    local
                })
                .collect();
            for p in partials {
                accum.merge(p);
            }
        } else {
            for (sub_abs, sub_rel) in subdirs {
                walk_dir_recursive(
                    &sub_abs,
                    &sub_rel,
                    depth + 1,
                    canonical_root,
                    matcher,
                    mode,
                    now_s,
                    prev_cache,
                    accum,
                );
            }
        }

        if track_subtree {
            if let Some((ms, mn)) = dir_mtime {
                let subtree_entries = accum.entries[start_len..].to_vec();
                accum.cache.insert(
                    rel_dir.to_string(),
                    CachedSubtree {
                        mtime_secs: ms,
                        mtime_nanos: mn,
                        entries: subtree_entries,
                    },
                );
            }
        }
    }

    pub fn walk_root(
        canonical_root: &Path,
        matcher: &IgnoreMatcher,
        mode: ScanMode,
        now_s: i64,
        prev_cache: &HashMap<String, CachedSubtree>,
    ) -> WalkAccum {
        let mut accum = WalkAccum::default();
        walk_dir_recursive(
            canonical_root,
            "",
            0,
            canonical_root,
            matcher,
            mode,
            now_s,
            prev_cache,
            &mut accum,
        );
        accum
    }
}

/// High-speed parallel pruned directory walker with optional incremental cold-subtree caching.
/// Accepts an optional reusable `rayon::ThreadPool` to avoid spawning/destroying OS threads per scan.
pub fn scan_html_files_with_pool(
    root: &Path,
    matcher: Arc<IgnoreMatcher>,
    pool: Option<&rayon::ThreadPool>,
    threads: usize,
    mode: ScanMode,
    prev_cache: &HashMap<String, CachedSubtree>,
) -> ScanOutput {
    let start = Instant::now();
    let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let now_s = now_secs();

    let run = || {
        #[cfg(target_os = "linux")]
        {
            linux_fast::walk_root(&canonical_root, &matcher, mode, now_s, prev_cache)
        }
        #[cfg(not(target_os = "linux"))]
        {
            portable_walk::walk_root(&canonical_root, &matcher, mode, now_s, prev_cache)
        }
    };

    let mut accum = if let Some(p) = pool {
        p.install(run)
    } else {
        match rayon::ThreadPoolBuilder::new()
            .num_threads(threads.max(1))
            .build()
        {
            Ok(temp_pool) => temp_pool.install(run),
            Err(_) => run(),
        }
    };

    accum.entries.sort_unstable_by(|a, b| {
        a.rel_path
            .to_ascii_lowercase()
            .cmp(&b.rel_path.to_ascii_lowercase())
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    let duration_ms = start.elapsed().as_millis() as u64;

    ScanOutput {
        entries: accum.entries,
        subtree_cache: accum.cache,
        duration_ms,
        dirs_walked: accum.dirs_walked,
        subtrees_cached: accum.subtrees_cached,
    }
}

pub fn scan_html_files(
    root: &Path,
    matcher: Arc<IgnoreMatcher>,
    threads: usize,
    mode: ScanMode,
    prev_cache: &HashMap<String, CachedSubtree>,
) -> ScanOutput {
    scan_html_files_with_pool(root, matcher, None, threads, mode, prev_cache)
}

pub fn cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join("snapshot.json")
}

pub fn load_disk_cache(state_dir: &Path, root: &Path, ignore_hash: u64) -> Option<DiskSnapshot> {
    let raw = fs::read(cache_path(state_dir)).ok()?;
    let snap: DiskSnapshot = serde_json::from_slice(&raw).ok()?;
    let root_str = root.to_string_lossy();
    if snap.schema_version != CACHE_SCHEMA_VERSION
        || snap.root != root_str
        || snap.ignore_hash != ignore_hash
    {
        return None;
    }
    Some(snap)
}

pub fn save_disk_cache(state_dir: &Path, snap: &DiskSnapshot) -> std::io::Result<()> {
    fs::create_dir_all(state_dir)?;
    let target = cache_path(state_dir);
    let data = serde_json::to_vec(snap)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut tmp = NamedTempFile::new_in(state_dir)?;
    tmp.write_all(&data)?;
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scan_prunes_and_follows_file_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("a.html"), "a").unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/b.HTM"), "b").unwrap();
        fs::write(root.join("docs/c.txt"), "c").unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/hidden.html"), "hidden").unwrap();
        fs::create_dir_all(root.join("skip")).unwrap();
        fs::write(root.join("skip/x.html"), "x").unwrap();
        fs::write(root.join(".viewerignore"), "skip/\n*.tmp.html\n").unwrap();
        fs::write(root.join("drop.tmp.html"), "drop").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("docs/b.HTM"), root.join("latest.html")).unwrap();

        let (matcher, _) = IgnoreMatcher::from_root(root);
        let out = scan_html_files(root, Arc::new(matcher), 2, ScanMode::Full, &HashMap::new());
        let paths: Vec<&str> = out.entries.iter().map(|e| e.rel_path.as_str()).collect();
        #[cfg(unix)]
        assert_eq!(paths, vec!["a.html", "docs/b.HTM", "latest.html"]);
        #[cfg(not(unix))]
        assert_eq!(paths, vec!["a.html", "docs/b.HTM"]);
    }
}
