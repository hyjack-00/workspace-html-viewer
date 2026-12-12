use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;

pub const IGNORE_FILE_NAME: &str = ".viewerignore";

pub const BUILTIN_IGNORED_DIRS: &[&str] = &[
    ".git",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "node_modules",
];

/// Compiled representation of `.viewerignore` rules plus built-in cache dirs.
/// Designed for fast early directory pruning and exact parity with the original
/// Python `_matches_ignore_pattern` semantics.
#[derive(Debug, Clone)]
pub struct IgnoreMatcher {
    builtin_dirs: HashSet<&'static str>,
    /// Exact directory prefixes from rules ending in `/` (without leading/trailing `/`).
    dir_prefixes: Vec<String>,
    /// Exact plain component names (rules without `/` and without glob metacharacters).
    exact_components: HashSet<String>,
    /// Glob patterns without `/` (matched against any path component).
    component_globs: GlobSet,
    /// Path patterns containing `/` (matched against full relative path, `*` crosses `/`).
    path_globs: GlobSet,
    /// Exact path rules containing `/` and no glob metacharacters (can safely prune dirs).
    exact_paths: HashSet<String>,
    /// Raw text hash for cache validation.
    pub content_hash: u64,
}

fn has_glob_meta(s: &str) -> bool {
    s.bytes().any(|b| matches!(b, b'*' | b'?' | b'[' | b']' | b'{' | b'}'))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

impl IgnoreMatcher {
    pub fn from_text(text: &str) -> Self {
        let builtin_dirs: HashSet<&'static str> = BUILTIN_IGNORED_DIRS.iter().copied().collect();
        let mut dir_prefixes = Vec::new();
        let mut exact_components = HashSet::new();
        let mut comp_builder = GlobSetBuilder::new();
        let mut path_builder = GlobSetBuilder::new();
        let mut exact_paths = HashSet::new();

        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let pattern = trimmed.trim_start_matches('/');
            if pattern.is_empty() {
                continue;
            }
            if let Some(dir_rule) = pattern.strip_suffix('/') {
                let cleaned = dir_rule.trim_end_matches('/');
                if !cleaned.is_empty() {
                    if has_glob_meta(cleaned) {
                        if !cleaned.contains('/') {
                            if let Ok(glob) = GlobBuilder::new(cleaned).literal_separator(false).build() {
                                comp_builder.add(glob);
                            }
                        } else {
                            if let Ok(glob) = GlobBuilder::new(cleaned).literal_separator(false).build() {
                                path_builder.add(glob);
                            }
                            if let Ok(glob) = GlobBuilder::new(&format!("{cleaned}/**")).literal_separator(false).build() {
                                path_builder.add(glob);
                            }
                        }
                    } else {
                        dir_prefixes.push(cleaned.to_string());
                    }
                }
            } else if !pattern.contains('/') {
                if !has_glob_meta(pattern) {
                    exact_components.insert(pattern.to_string());
                } else if let Ok(glob) = GlobBuilder::new(pattern).literal_separator(false).build() {
                    comp_builder.add(glob);
                }
            } else {
                if !has_glob_meta(pattern) {
                    exact_paths.insert(pattern.to_string());
                }
                if let Ok(glob) = GlobBuilder::new(pattern).literal_separator(false).build() {
                    path_builder.add(glob);
                }
            }
        }

        let component_globs = comp_builder.build().unwrap_or_else(|_| GlobSet::empty());
        let path_globs = path_builder.build().unwrap_or_else(|_| GlobSet::empty());

        Self {
            builtin_dirs,
            dir_prefixes,
            exact_components,
            component_globs,
            path_globs,
            exact_paths,
            content_hash: fnv1a_64(text.as_bytes()),
        }
    }

    pub fn from_root(root: &Path) -> (Self, String) {
        let text = read_ignore_text(root);
        let matcher = Self::from_text(&text);
        (matcher, text)
    }

    /// Fast check whether a single directory entry (with known `name` and relative POSIX path `rel_path`)
    /// can be pruned completely before recursing into it.
    #[inline]
    pub fn should_prune_dir(&self, name: &str, rel_path: &str) -> bool {
        if self.builtin_dirs.contains(name) || self.exact_components.contains(name) {
            return true;
        }
        if !self.component_globs.is_empty() && self.component_globs.is_match(name) {
            return true;
        }
        if self.exact_paths.contains(rel_path) {
            return true;
        }
        for exact in &self.exact_paths {
            if rel_path.len() > exact.len()
                && rel_path.starts_with(exact.as_str())
                && rel_path.as_bytes()[exact.len()] == b'/'
            {
                return true;
            }
        }
        for prefix in &self.dir_prefixes {
            if rel_path == prefix
                || (rel_path.len() > prefix.len()
                    && rel_path.starts_with(prefix.as_str())
                    && rel_path.as_bytes()[prefix.len()] == b'/')
            {
                return true;
            }
        }
        if !self.path_globs.is_empty() && self.path_globs.is_match(rel_path) {
            return true;
        }
        false
    }

    /// Check whether a file's relative POSIX path (e.g. `reports/private-a.html`) is ignored.
    pub fn is_ignored(&self, rel_path: &str) -> bool {
        let rel_path = rel_path.trim_matches('/');
        if rel_path.is_empty() {
            return false;
        }
        for part in rel_path.split('/') {
            if self.builtin_dirs.contains(part) || self.exact_components.contains(part) {
                return true;
            }
            if !self.component_globs.is_empty() && self.component_globs.is_match(part) {
                return true;
            }
        }
        for prefix in &self.dir_prefixes {
            if rel_path == prefix
                || (rel_path.len() > prefix.len()
                    && rel_path.starts_with(prefix.as_str())
                    && rel_path.as_bytes()[prefix.len()] == b'/')
            {
                return true;
            }
        }
        if self.exact_paths.contains(rel_path) {
            return true;
        }
        for exact in &self.exact_paths {
            if rel_path.len() > exact.len()
                && rel_path.starts_with(exact.as_str())
                && rel_path.as_bytes()[exact.len()] == b'/'
            {
                return true;
            }
        }
        if !self.path_globs.is_empty() && self.path_globs.is_match(rel_path) {
            return true;
        }
        false
    }
}

pub fn read_ignore_text(root: &Path) -> String {
    fs::read_to_string(root.join(IGNORE_FILE_NAME)).unwrap_or_default()
}

pub fn write_ignore_text(root: &Path, text: &str) -> std::io::Result<()> {
    let normalized = text.replace("\r\n", "\n");
    let target = root.join(IGNORE_FILE_NAME);
    let mut tmp = NamedTempFile::new_in(root)?;
    tmp.write_all(normalized.as_bytes())?;
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ignore_rules_parity() {
        let rules = "# comment\nskip/\n*.tmp.html\nreports/private*.html\nmsmodeling-tpe\nprecision_testing_open/.tmp/archived\n";
        let m = IgnoreMatcher::from_text(rules);

        assert!(m.is_ignored("skip/hidden.html"));
        assert!(m.should_prune_dir("skip", "skip"));
        assert!(!m.is_ignored("skip_other/a.html"));

        assert!(m.is_ignored("drop.tmp.html"));
        assert!(m.is_ignored("a/b/drop.tmp.html"));
        assert!(!m.is_ignored("keep.html"));

        assert!(m.is_ignored("reports/private-a.html"));
        assert!(!m.should_prune_dir("reports", "reports"));
        assert!(!m.is_ignored("reports/public.html"));

        assert!(m.should_prune_dir("msmodeling-tpe", "msmodeling-tpe"));
        assert!(m.is_ignored("msmodeling-tpe/foo/bar.html"));

        assert!(m.should_prune_dir("archived", "precision_testing_open/.tmp/archived"));
        assert!(!m.should_prune_dir(".tmp", "precision_testing_open/.tmp"));
        assert!(m.is_ignored("precision_testing_open/.tmp/archived"));
        assert!(m.is_ignored(".git/config.html"));
    }
}
