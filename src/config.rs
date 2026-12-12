use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ViewerConfig {
    /// Directory relative paths (POSIX, no leading/trailing slash) collapsed by default.
    #[serde(default)]
    pub collapsed_dirs: Vec<String>,
    /// Maximum folder depth shown as tree nodes before flattening (1..=6, 0 = flat list).
    #[serde(default = "default_max_tree_depth")]
    pub max_tree_depth: u8,
    /// Sort mode: "path_asc", "mtime_desc", "size_desc".
    #[serde(default = "default_sort")]
    pub sort: String,
}

fn default_max_tree_depth() -> u8 {
    2
}

fn default_sort() -> String {
    "path_asc".to_string()
}

impl Default for ViewerConfig {
    fn default() -> Self {
        Self {
            collapsed_dirs: Vec::new(),
            max_tree_depth: default_max_tree_depth(),
            sort: default_sort(),
        }
    }
}

impl ViewerConfig {
    pub fn normalize(&mut self) {
        let mut uniq = BTreeSet::new();
        for d in &self.collapsed_dirs {
            let clean = d.trim().trim_matches('/').to_string();
            if !clean.is_empty() && !clean.contains("..") && !clean.contains('\0') {
                uniq.insert(clean);
            }
        }
        self.collapsed_dirs = uniq.into_iter().collect();
        if self.max_tree_depth > 6 {
            self.max_tree_depth = 6;
        }
        if !matches!(self.sort.as_str(), "path_asc" | "mtime_desc" | "size_desc") {
            self.sort = default_sort();
        }
    }

    pub fn set_dir_collapsed(&mut self, dir: &str, collapsed: bool) {
        let clean = dir.trim().trim_matches('/').to_string();
        if clean.is_empty() || clean.contains("..") || clean.contains('\0') {
            return;
        }
        let mut set: BTreeSet<String> = self.collapsed_dirs.iter().cloned().collect();
        if collapsed {
            set.insert(clean);
        } else {
            set.remove(&clean);
        }
        self.collapsed_dirs = set.into_iter().collect();
    }
}

pub fn config_path(state_dir: &Path) -> PathBuf {
    state_dir.join("config.json")
}

pub fn load_config(state_dir: &Path, root: &Path) -> ViewerConfig {
    let path = config_path(state_dir);
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(mut cfg) = serde_json::from_str::<ViewerConfig>(&raw) {
            cfg.normalize();
            return cfg;
        }
    }
    // First-time default: if `precision_testing_open` exists in workspace, collapse it by default.
    let mut cfg = ViewerConfig::default();
    if root.join("precision_testing_open").is_dir() {
        cfg.collapsed_dirs.push("precision_testing_open".to_string());
    }
    let _ = save_config(state_dir, &cfg);
    cfg
}

pub fn save_config(state_dir: &Path, cfg: &ViewerConfig) -> std::io::Result<()> {
    fs::create_dir_all(state_dir)?;
    let target = config_path(state_dir);
    let data = serde_json::to_vec_pretty(cfg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut tmp = NamedTempFile::new_in(state_dir)?;
    tmp.write_all(&data)?;
    tmp.flush()?;
    tmp.persist(target).map_err(|e| e.error)?;
    Ok(())
}
