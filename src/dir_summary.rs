use crate::http::{is_sensitive_segment, safe_resolve};
use crate::llm::DeepSeekClient;
use crate::scanner::HtmlEntry;
use std::io::Read;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{info, warn};

const SUMMARY_SYSTEM_PROMPT: &str = "\
你为代码仓库的目录撰写极简介绍。
读者只懂计算机科学基础概念，不了解任何硬件生态、工程技巧和项目背景。
要求：
1. 每个目录最多两句话，简短直白、通俗易懂。
2. 明确说出这个目录做什么，并与同级其他目录区分开。
3. 只输出合法 JSON 对象，键为目录路径，值为对应的中文简介，不要输出其他文字。";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirSummaryEntry {
    pub summary: String,
    pub fingerprint: u64,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedSummaries {
    version: u32,
    entries: BTreeMap<String, DirSummaryEntry>,
}

pub struct DirSummaryManager {
    root: PathBuf,
    cache_path: PathBuf,
    llm: DeepSeekClient,
    entries: RwLock<BTreeMap<String, DirSummaryEntry>>,
    running: AtomicBool,
}

impl DirSummaryManager {
    pub fn new(root: PathBuf, state_dir: PathBuf, llm: DeepSeekClient) -> Arc<Self> {
        let _ = fs::create_dir_all(&state_dir);
        let cache_path = state_dir.join("dir_summaries.json");
        let loaded = load_cache(&cache_path);
        info!(
            "loaded {} cached L1/L2 directory summaries from {}",
            loaded.len(),
            cache_path.display()
        );
        Arc::new(Self {
            root,
            cache_path,
            llm,
            entries: RwLock::new(loaded),
            running: AtomicBool::new(false),
        })
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn is_configured(&self) -> bool {
        self.llm.is_configured()
    }

    pub fn get_summaries_map(&self) -> BTreeMap<String, String> {
        let guard = self.entries.read().unwrap();
        guard
            .iter()
            .map(|(k, v)| (k.clone(), v.summary.clone()))
            .collect()
    }

    /// Format a compact, token-efficient summary block for Stage 1 prompts.
    pub fn format_for_prompt(&self, target_html: Option<&str>) -> String {
        let guard = self.entries.read().unwrap();
        if guard.is_empty() {
            return String::new();
        }

        let (target_l1, target_l2) = match target_html {
            Some(p) => {
                let parts: Vec<&str> = p.split('/').collect();
                let l1 = if parts.len() > 1 {
                    Some(parts[0].to_string())
                } else {
                    None
                };
                let l2 = if parts.len() > 2 {
                    Some(format!("{}/{}", parts[0], parts[1]))
                } else {
                    None
                };
                (l1, l2)
            }
            None => (None, None),
        };

        let mut out = String::new();
        if let Some(ref l1) = target_l1 {
            if let Some(e) = guard.get(l1) {
                out.push_str(&format!("- [当前一级目录] {l1}: {}\n", e.summary));
            }
        }
        if let Some(ref l2) = target_l2 {
            if let Some(e) = guard.get(l2) {
                out.push_str(&format!("- [当前二级目录] {l2}: {}\n", e.summary));
            }
        }

        // Include sibling L2 summaries under the same L1, plus all L1 summaries for workspace context.
        out.push_str("\n工作区一级目录概览：\n");
        for (dir, entry) in guard.iter() {
            if !dir.contains('/') {
                out.push_str(&format!("- {dir}: {}\n", entry.summary));
            }
        }
        if let Some(ref l1) = target_l1 {
            let prefix = format!("{l1}/");
            let mut has_l2 = false;
            for (dir, entry) in guard.iter() {
                if dir.starts_with(&prefix) {
                    if !has_l2 {
                        out.push_str(&format!("\n{l1} 下二级目录：\n"));
                        has_l2 = true;
                    }
                    out.push_str(&format!("- {dir}: {}\n", entry.summary));
                }
            }
        }
        out
    }

    /// Trigger an asynchronous background pass to summarize any missing or stale L1/L2 directories.
    pub fn trigger_background_sync(self: &Arc<Self>, files: Vec<HtmlEntry>, force: bool) {
        if !self.llm.is_configured() {
            return;
        }
        if self
            .running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }

        let this = Arc::clone(self);
        tokio::spawn(async move {
            let res = this.run_sync(files, force).await;
            this.running.store(false, Ordering::Release);
            if let Err(e) = res {
                warn!("directory summary sync error: {e}");
            }
        });
    }

    async fn run_sync(&self, files: Vec<HtmlEntry>, force: bool) -> Result<(), String> {
        let (l1_dirs, l2_by_l1, samples_by_dir) = collect_l1_l2_dirs(&files);
        if l1_dirs.is_empty() {
            return Ok(());
        }

        // 1. Identify L1 directories needing summary.
        let mut l1_todo = Vec::new();
        for dir in &l1_dirs {
            let clue = build_dir_clue(&self.root, dir, samples_by_dir.get(dir));
            let fp = fnv1a_hash(clue.as_bytes());
            let needs = force
                || self
                    .entries
                    .read()
                    .unwrap()
                    .get(dir)
                    .map(|e| e.fingerprint != fp || e.summary.is_empty())
                    .unwrap_or(true);
            if needs {
                l1_todo.push((dir.clone(), clue, fp));
            }
        }

        // Batch L1 dirs in groups of 10 so siblings are contrasted against each other.
        for chunk in l1_todo.chunks(10) {
            let mut user_prompt = String::from(
                "以下是工作区的一级目录及其线索，请为每个目录写 1~2 句简洁中文说明（零背景可读，且彼此区分）：\n\n",
            );
            for (dir, clue, _) in chunk {
                user_prompt.push_str(&format!("### {dir}\n{clue}\n\n"));
            }

            match self
                .llm
                .chat_simple(SUMMARY_SYSTEM_PROMPT, &user_prompt, "low", 2400)
                .await
            {
                Ok(raw) => {
                    if let Some(parsed) = parse_json_string_map(&raw) {
                        let now = now_ms();
                        let mut changed = false;
                        {
                            let mut guard = self.entries.write().unwrap();
                            for (dir, _, fp) in chunk {
                                if let Some(summary) = parsed.get(dir) {
                                    let clean: String = summary.trim().chars().take(300).collect();
                                    if !clean.is_empty() {
                                        guard.insert(
                                            dir.clone(),
                                            DirSummaryEntry {
                                                summary: clean,
                                                fingerprint: *fp,
                                                updated_at_ms: now,
                                            },
                                        );
                                        changed = true;
                                    }
                                }
                            }
                        }
                        if changed {
                            self.save_cache();
                        }
                    } else {
                        warn!("failed to parse L1 summary JSON response");
                    }
                }
                Err(e) => {
                    warn!("L1 summary batch failed: {e}");
                }
            }
        }

        // 2. Summarize L2 directories grouped by parent L1.
        for (l1, l2_list) in &l2_by_l1 {
            let mut l2_todo = Vec::new();
            for dir in l2_list {
                let clue = build_dir_clue(&self.root, dir, samples_by_dir.get(dir));
                let fp = fnv1a_hash(clue.as_bytes());
                let needs = force
                    || self
                        .entries
                        .read()
                        .unwrap()
                        .get(dir)
                        .map(|e| e.fingerprint != fp || e.summary.is_empty())
                        .unwrap_or(true);
                if needs {
                    l2_todo.push((dir.clone(), clue, fp));
                }
            }
            if l2_todo.is_empty() {
                continue;
            }

            let parent_summary = self
                .entries
                .read()
                .unwrap()
                .get(l1)
                .map(|e| e.summary.clone())
                .unwrap_or_default();

            for chunk in l2_todo.chunks(8) {
                let mut user_prompt = format!(
                    "一级目录 `{l1}` 的简介：{parent_summary}\n\n请为它下面的这些二级目录各写 1~2 句简洁中文说明（零背景可读，突出与同级目录的区别）：\n\n"
                );
                for (dir, clue, _) in chunk {
                    user_prompt.push_str(&format!("### {dir}\n{clue}\n\n"));
                }

                match self
                    .llm
                    .chat_simple(SUMMARY_SYSTEM_PROMPT, &user_prompt, "low", 2000)
                    .await
                {
                    Ok(raw) => {
                        if let Some(parsed) = parse_json_string_map(&raw) {
                            let now = now_ms();
                            let mut changed = false;
                            {
                                let mut guard = self.entries.write().unwrap();
                                for (dir, _, fp) in chunk {
                                    if let Some(summary) = parsed.get(dir) {
                                        let clean = summary.trim().to_string();
                                        if !clean.is_empty() {
                                            guard.insert(
                                                dir.clone(),
                                                DirSummaryEntry {
                                                    summary: clean,
                                                    fingerprint: *fp,
                                                    updated_at_ms: now,
                                                },
                                            );
                                            changed = true;
                                        }
                                    }
                                }
                            }
                            if changed {
                                self.save_cache();
                            }
                        } else {
                            warn!("failed to parse L2 summary JSON for {l1}");
                        }
                    }
                    Err(e) => {
                        warn!("L2 summary batch for {l1} failed: {e}");
                    }
                }
            }
        }

        info!(
            "directory summary sync complete (cached={} dirs)",
            self.entries.read().unwrap().len()
        );
        Ok(())
    }

    fn save_cache(&self) {
        let persisted = PersistedSummaries {
            version: 1,
            entries: self.entries.read().unwrap().clone(),
        };
        let Ok(bytes) = serde_json::to_vec_pretty(&persisted) else {
            return;
        };
        let Some(parent) = self.cache_path.parent() else {
            return;
        };
        let _ = fs::create_dir_all(parent);
        if let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent) {
            if tmp.write_all(&bytes).is_ok() && tmp.flush().is_ok() {
                let _ = tmp.persist(&self.cache_path);
            }
        }
    }
}

fn collect_l1_l2_dirs(
    files: &[HtmlEntry],
) -> (
    Vec<String>,
    BTreeMap<String, Vec<String>>,
    HashMap<String, Vec<String>>,
) {
    let mut l1_set = BTreeSet::new();
    let mut l2_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut samples: HashMap<String, Vec<String>> = HashMap::new();

    for f in files {
        let parts: Vec<&str> = f.rel_path.split('/').collect();
        if parts.len() > 1 {
            let l1 = parts[0].to_string();
            l1_set.insert(l1.clone());
            let entry = samples.entry(l1.clone()).or_default();
            if entry.len() < 5 {
                entry.push(f.rel_path.clone());
            }
            if parts.len() > 2 {
                let l2 = format!("{}/{}", parts[0], parts[1]);
                l2_map.entry(l1).or_default().insert(l2.clone());
                let entry2 = samples.entry(l2).or_default();
                if entry2.len() < 5 {
                    entry2.push(f.rel_path.clone());
                }
            }
        }
    }

    let l1_vec: Vec<String> = l1_set.into_iter().collect();
    let l2_vec_map = l2_map
        .into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect();
    (l1_vec, l2_vec_map, samples)
}

fn build_dir_clue(root: &Path, rel_dir: &str, sample_htmls: Option<&Vec<String>>) -> String {
    let Some(full_dir) = safe_resolve(root, rel_dir) else {
        return String::new();
    };
    let mut out = String::new();

    // Top-level entries in this directory (capped to 18 names).
    if let Ok(rd) = fs::read_dir(&full_dir) {
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if is_sensitive_segment(&name) {
                    return None;
                }
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                Some(if is_dir { format!("{name}/") } else { name })
            })
            .collect();
        names.sort();
        names.truncate(18);
        if !names.is_empty() {
            out.push_str("目录项: ");
            out.push_str(&names.join(", "));
            out.push('\n');
        }
    }

    // Small bounded README snippet if present (strictly resolved inside root).
    for candidate in ["README.md", "readme.md", "README.txt", "CLAUDE.md"] {
        let rel_candidate = format!("{rel_dir}/{candidate}");
        let Some(p) = safe_resolve(root, &rel_candidate) else {
            continue;
        };
        if !p.is_file() {
            continue;
        }
        if let Ok(file) = fs::File::open(&p) {
            let mut buf = Vec::new();
            if file.take(16 * 1024).read_to_end(&mut buf).is_ok() {
                let content = String::from_utf8_lossy(&buf);
                let snippet: String = content
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .take(10)
                    .collect::<Vec<_>>()
                    .join(" ");
                let truncated: String = snippet.chars().take(420).collect();
                if !truncated.is_empty() {
                    out.push_str(&format!("{candidate} 摘录: {truncated}\n"));
                    break;
                }
            }
        }
    }

    // Sample HTML paths & titles (strictly resolved inside root).
    if let Some(htmls) = sample_htmls {
        if !htmls.is_empty() {
            out.push_str("包含的 HTML 示例: ");
            let mut items = Vec::new();
            for rel in htmls.iter().take(4) {
                let title = safe_resolve(root, rel).and_then(|p| extract_html_title(&p));
                if let Some(t) = title {
                    items.push(format!("{rel} (标题: {t})"));
                } else {
                    items.push(rel.clone());
                }
            }
            out.push_str(&items.join("; "));
            out.push('\n');
        }
    }

    out
}

fn extract_html_title(path: &Path) -> Option<String> {
    let mut f = fs::File::open(path).ok()?;
    let mut buf = [0u8; 8192];
    let n = std::io::Read::read(&mut f, &mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let lower = text.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_open = lower[start..].find('>')? + start + 1;
    let end = lower[after_open..].find("</title>")? + after_open;
    let title = text[after_open..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() {
        None
    } else {
        Some(title.chars().take(80).collect())
    }
}

pub fn parse_json_string_map(raw: &str) -> Option<HashMap<String, String>> {
    let trimmed = raw.trim();
    if let Ok(m) = serde_json::from_str::<HashMap<String, String>>(trimmed) {
        return Some(m);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<HashMap<String, String>>(&trimmed[start..=end]).ok()
}

fn load_cache(path: &Path) -> BTreeMap<String, DirSummaryEntry> {
    let Ok(bytes) = fs::read(path) else {
        return BTreeMap::new();
    };
    serde_json::from_slice::<PersistedSummaries>(&bytes)
        .map(|p| p.entries)
        .unwrap_or_default()
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_json_with_markdown_fence() {
        let raw = "```json\n{\"proj_a\": \"简介A。\", \"proj_b\": \"简介B。\"}\n```";
        let m = parse_json_string_map(raw).expect("parse map");
        assert_eq!(m.get("proj_a").map(String::as_str), Some("简介A。"));
        assert_eq!(m.get("proj_b").map(String::as_str), Some("简介B。"));
    }
}
