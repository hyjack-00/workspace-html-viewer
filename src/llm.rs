use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tracing::{info, warn};

const DSH_FAST_NOTOOLS_PATCH_YML: &str = "\
- id: tool-bash
  disabled: true
- id: tool-pwsh
  disabled: true
- id: tool-web
  disabled: true
- id: tool-workflow
  disabled: true
- id: workflow-ptc
  disabled: true
- id: ptc-runtime
  disabled: true
- id: tool-jobs
  disabled: true
- id: tool-subagent
  disabled: true
- id: tool-subagent-fork
  disabled: true
- id: tool-subagent-control
  disabled: true
- id: tool-working-directory
  disabled: true
- id: tool-skill
  disabled: true
- id: tool-goal
  disabled: true
- id: tool-plugin-manager
  disabled: true
- id: tool-fs
  disabled: true
- id: tool-fs-search
  disabled: true
- id: agent-instructions
  disabled: true
- id: session-telemetry-otel
  disabled: true
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistantBackend {
    Builtin,
    Dsh,
}

impl AssistantBackend {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dsh" => Self::Dsh,
            _ => Self::Builtin,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Dsh => "dsh",
        }
    }
}

#[derive(Clone)]
pub struct DeepSeekClient {
    backend: AssistantBackend,
    api_key: Option<String>,
    base_url: String,
    model: String,
    dsh_bin: Option<PathBuf>,
    dsh_fast_patch_path: Option<PathBuf>,
    root: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: ToolFunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone)]
pub struct ChatReply {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Deserialize)]
struct ApiResponse {
    choices: Vec<ApiChoice>,
}

#[derive(Deserialize)]
struct ApiChoice {
    message: ApiMessage,
}

#[derive(Deserialize)]
struct ApiMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCall>>,
}

impl DeepSeekClient {
    pub fn for_builtin(state_dir: &Path, import_dsh_key: bool, interactive: bool) -> Self {
        let api_key = resolve_or_authorize_api_key(state_dir, import_dsh_key, interactive);
        let base_url = resolve_base_url();
        let model = resolve_model();
        Self {
            backend: AssistantBackend::Builtin,
            api_key,
            base_url,
            model,
            dsh_bin: None,
            dsh_fast_patch_path: None,
            root: None,
        }
    }

    pub fn for_dsh(root: PathBuf, state_dir: &Path, dsh_bin: Option<PathBuf>) -> Self {
        let _ = fs::create_dir_all(state_dir);
        let patch_path = state_dir.join("dsh-fast-notools.patch.yml");
        let _ = fs::write(&patch_path, DSH_FAST_NOTOOLS_PATCH_YML);
        Self {
            backend: AssistantBackend::Dsh,
            api_key: None,
            base_url: resolve_base_url(),
            model: "dsh (host)".to_string(),
            dsh_bin,
            dsh_fast_patch_path: Some(patch_path),
            root: Some(root),
        }
    }

    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            backend: AssistantBackend::Builtin,
            api_key: None,
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-flash".to_string(),
            dsh_bin: None,
            dsh_fast_patch_path: None,
            root: None,
        }
    }

    pub fn backend(&self) -> AssistantBackend {
        self.backend
    }

    pub fn is_configured(&self) -> bool {
        match self.backend {
            AssistantBackend::Builtin => {
                self.api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
            }
            AssistantBackend::Dsh => self.dsh_bin.is_some(),
        }
    }

    pub fn model_name(&self) -> &str {
        &self.model
    }

    pub async fn chat_simple(
        &self,
        system: &str,
        user: &str,
        effort: &str,
        max_tokens: u32,
    ) -> Result<String, String> {
        let messages = vec![
            ChatMessage {
                role: "system".to_string(),
                content: Some(system.to_string()),
                tool_calls: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: "user".to_string(),
                content: Some(user.to_string()),
                tool_calls: None,
                tool_call_id: None,
            },
        ];
        let reply = self.chat_messages(&messages, None, effort, max_tokens).await?;
        Ok(reply.content)
    }

    pub async fn chat_messages(
        &self,
        messages: &[ChatMessage],
        tools: Option<&[Value]>,
        effort: &str,
        max_tokens: u32,
    ) -> Result<ChatReply, String> {
        if self.backend == AssistantBackend::Dsh {
            return self.chat_via_dsh_fast(messages).await;
        }
        self.chat_via_http(messages, tools, effort, max_tokens).await
    }

    async fn chat_via_dsh_fast(&self, messages: &[ChatMessage]) -> Result<ChatReply, String> {
        let Some(dsh_bin) = self.dsh_bin.as_ref() else {
            return Err(
                "未找到宿主机 dsh 命令（请确认 dsh 在 PATH 中，或使用 --dsh-bin 指定路径）"
                    .to_string(),
            );
        };
        let Some(patch_path) = self.dsh_fast_patch_path.as_ref() else {
            return Err("缺少 dsh 速读策略文件".to_string());
        };
        if let Some(parent) = patch_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建策略目录失败: {e}"))?;
        }
        fs::write(patch_path, DSH_FAST_NOTOOLS_PATCH_YML)
            .map_err(|e| format!("写入 dsh 速读策略失败: {e}"))?;

        let mut prompt = String::new();
        for m in messages {
            if let Some(ref c) = m.content {
                match m.role.as_str() {
                    "system" => {
                        prompt.push_str(c);
                        prompt.push_str("\n\n");
                    }
                    "assistant" => {
                        prompt.push_str("[历史助手回答]\n");
                        prompt.push_str(c);
                        prompt.push_str("\n\n");
                    }
                    _ => {
                        prompt.push_str(c);
                        prompt.push_str("\n\n");
                    }
                }
            }
        }

        let mut cmd = Command::new(dsh_bin);
        cmd.kill_on_drop(true);
        if let Some(ref r) = self.root {
            cmd.current_dir(r);
        }
        cmd.arg("--profile")
            .arg("headless")
            .arg("--patch")
            .arg(patch_path)
            .arg("--json")
            .arg("--permission-mode")
            .arg("read-only")
            .arg("--approval-policy")
            .arg("never")
            .arg("-")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 dsh 速读失败: {e}"))?;
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), async move {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(prompt.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
            child.wait_with_output().await
        })
        .await
        .map_err(|_| "dsh 速读超时 (60s)".to_string())?
        .map_err(|e| format!("等待 dsh 速读返回失败: {e}"))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut final_text = String::new();
        let mut streamed_text = String::new();
        for line in stdout.lines() {
            let trimmed = line.trim();
            if !trimmed.starts_with('{') {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            match v.get("type").and_then(|t| t.as_str()) {
                Some("final") => {
                    if let Some(t) = v.get("text").and_then(|s| s.as_str()) {
                        final_text = t.to_string();
                    }
                }
                Some("text") => {
                    if let Some(t) = v.get("text").and_then(|s| s.as_str()) {
                        streamed_text.push_str(t);
                    }
                }
                _ => {}
            }
        }
        let content = if !final_text.trim().is_empty() {
            final_text.trim().to_string()
        } else {
            streamed_text.trim().to_string()
        };
        if !output.status.success() && content.is_empty() {
            return Err(format!("dsh 速读退出码 {}", output.status));
        }
        Ok(ChatReply {
            content,
            tool_calls: Vec::new(),
        })
    }

    async fn chat_via_http(
        &self,
        messages: &[ChatMessage],
        tools: Option<&[Value]>,
        effort: &str,
        max_tokens: u32,
    ) -> Result<ChatReply, String> {
        let Some(api_key) = self.api_key.as_deref().filter(|k| !k.is_empty()) else {
            return Err(
                "AI 助手未配置 DEEPSEEK_API_KEY（请运行 --init-auth 授权导入，设置环境变量，或改用 --assistant-backend dsh）"
                    .to_string(),
            );
        };

        let mut body = json!({
            "model": self.model,
            "reasoning_effort": effort,
            "max_tokens": max_tokens,
            "messages": messages,
        });
        if let Some(t) = tools {
            if !t.is_empty() {
                body["tools"] = Value::Array(t.to_vec());
                body["tool_choice"] = json!("auto");
            }
        }
        let body_bytes =
            serde_json::to_vec(&body).map_err(|e| format!("序列化 LLM 请求失败: {e}"))?;

        let mut cfg_file =
            tempfile::NamedTempFile::new().map_err(|e| format!("创建临时配置失败: {e}"))?;
        let clean_key: String = api_key
            .chars()
            .filter(|&c| c != '\r' && c != '\n' && !c.is_control())
            .collect();
        let escaped_key = clean_key.replace('\\', "\\\\").replace('"', "\\\"");
        writeln!(cfg_file, "header = \"Authorization: Bearer {escaped_key}\"")
            .and_then(|_| cfg_file.flush())
            .map_err(|e| format!("写入临时配置失败: {e}"))?;

        let url = format!("{}/chat/completions", self.base_url);
        let mut last_err = String::new();
        let mut resp_body_owned = String::new();

        for attempt in 0..3u8 {
            if attempt > 0 {
                let backoff_ms = if attempt == 1 { 600 } else { 1500 };
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
            }
            let mut cmd = Command::new("curl");
            cmd.kill_on_drop(true)
                .arg("-sS")
                .arg("--proto")
                .arg("=http,https")
                .arg("--connect-timeout")
                .arg("12")
                .arg("--max-time")
                .arg("60")
                .arg("-K")
                .arg(cfg_file.path())
                .arg("-H")
                .arg("Content-Type: application/json")
                .arg("-X")
                .arg("POST")
                .arg("--data-binary")
                .arg("@-")
                .arg("-w")
                .arg("\n%{http_code}")
                .arg("--")
                .arg(&url)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return Err(format!("启动 curl 请求失败: {e}")),
            };

            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(&body_bytes).await;
                let _ = stdin.shutdown().await;
            }

            let output = match child.wait_with_output().await {
                Ok(o) => o,
                Err(e) => {
                    last_err = format!("等待 LLM 响应失败: {e}");
                    continue;
                }
            };

            if !output.status.success() {
                let err_txt = String::from_utf8_lossy(&output.stderr).trim().to_string();
                let code = output.status.code().unwrap_or(-1);
                last_err = format!("LLM 网络请求失败: {err_txt}");
                // Retry transient DNS/connect/TLS/timeout errors (curl codes 6,7,28,35,52,56)
                if matches!(code, 6 | 7 | 28 | 35 | 52 | 56) && attempt < 2 {
                    warn!("transient curl error (attempt {}): {last_err}", attempt + 1);
                    continue;
                }
                drop(cfg_file);
                return Err(last_err);
            }

            let raw_stdout = String::from_utf8_lossy(&output.stdout);
            let (resp_body, status_str) = raw_stdout
                .rsplit_once('\n')
                .unwrap_or((raw_stdout.as_ref(), "000"));
            let status_code: u16 = status_str.trim().parse().unwrap_or(0);

            if (200..300).contains(&status_code) {
                resp_body_owned = resp_body.to_string();
                break;
            }

            let preview: String = resp_body.chars().take(240).collect();
            last_err = format!("LLM 接口返回 HTTP {status_code}: {preview}");
            if matches!(status_code, 429 | 500 | 502 | 503 | 504) && attempt < 2 {
                warn!("transient LLM HTTP {status_code} (attempt {}), retrying", attempt + 1);
                continue;
            }
            drop(cfg_file);
            return Err(last_err);
        }
        drop(cfg_file);
        if resp_body_owned.is_empty() {
            return Err(if last_err.is_empty() {
                "LLM 请求失败".to_string()
            } else {
                last_err
            });
        }

        let parsed: ApiResponse = serde_json::from_str(&resp_body_owned)
            .map_err(|e| format!("解析 LLM 响应 JSON 失败: {e}"))?;
        let Some(choice) = parsed.choices.into_iter().next() else {
            return Err("LLM 返回了空的 choices".to_string());
        };

        Ok(ChatReply {
            content: choice.message.content.unwrap_or_default().trim().to_string(),
            tool_calls: choice.message.tool_calls.unwrap_or_default(),
        })
    }
}

fn resolve_base_url() -> String {
    std::env::var("DEEPSEEK_BASE_URL")
        .ok()
        .filter(|s| {
            let t = s.trim();
            (t.starts_with("https://") || t.starts_with("http://"))
                && !t.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .unwrap_or_else(|| "https://api.deepseek.com".to_string())
        .trim_end_matches('/')
        .to_string()
}

fn resolve_model() -> String {
    std::env::var("DEEPSEEK_MODEL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "deepseek-flash".to_string())
}

pub fn auth_env_path(state_dir: &Path) -> PathBuf {
    state_dir.join("auth.env")
}

/// Resolve DEEPSEEK_API_KEY for `builtin` backend:
/// 1. Process env `DEEPSEEK_API_KEY`
/// 2. Previously authorized `<state_dir>/auth.env`
/// 3. Discover in `$DSH_HOME/.credentials.yaml` / `~/.dsh/.credentials.yaml` / `~/.dsh/.env`
///    and require explicit user consent (interactive prompt or `--import-dsh-key`).
pub fn resolve_or_authorize_api_key(
    state_dir: &Path,
    import_dsh_key: bool,
    interactive: bool,
) -> Option<String> {
    if let Ok(v) = std::env::var("DEEPSEEK_API_KEY") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    let saved_path = auth_env_path(state_dir);
    if let Ok(content) = fs::read_to_string(&saved_path) {
        if let Some(k) = parse_env_key(&content) {
            return Some(k);
        }
    }

    // Look for existing DSH credentials to offer authorized import.
    let discovered = discover_dsh_key();
    let Some((source_path, key)) = discovered else {
        return None;
    };

    if import_dsh_key {
        if let Err(e) = save_authorized_key(&saved_path, &key) {
            warn!("failed to persist imported key to {}: {e}", saved_path.display());
        } else {
            info!(
                "imported DEEPSEEK_API_KEY from {} into {} (--import-dsh-key)",
                source_path.display(),
                saved_path.display()
            );
        }
        return Some(key);
    }

    if interactive && is_stdin_tty() {
        eprintln!("\n=== Workspace HTML Viewer 首次认证引导 (builtin 模式) ===");
        eprintln!("内置 builtin 助手通过直连 DeepSeek API 提供高速（~2s）且严格锁死在 --root 目录内的只读分析，");
        eprintln!("无需启动完整系统 DSH harness，也不包含任何外部写入或 shell 能力。");
        eprintln!(
            "当前未设置 DEEPSEEK_API_KEY，但检测到本机 DSH 凭据文件: {}",
            source_path.display()
        );
        eprintln!("提示：如果你更希望全程直接调用宿主机 dsh 而无需导入 Key，可改用 `--assistant-backend dsh`。");
        eprint!(
            "是否授权将此 Key 导入到 {}（权限 0600）以启用 builtin 助手？[y/N]: ",
            saved_path.display()
        );
        let _ = io::stderr().flush();

        let mut answer = String::new();
        if io::stdin().read_line(&mut answer).is_ok() {
            let norm = answer.trim().to_ascii_lowercase();
            if norm == "y" || norm == "yes" {
                if let Err(e) = save_authorized_key(&saved_path, &key) {
                    warn!("保存授权 Key 失败: {e}");
                } else {
                    eprintln!("已授权并保存至 {}。\n", saved_path.display());
                }
                return Some(key);
            }
        }
        eprintln!("未授权导入 Key，将以纯浏览模式启动（AI 助手暂不可用）。\n");
        return None;
    }

    warn!(
        "found DEEPSEEK_API_KEY in {} but not yet authorized for builtin mode; run with `--init-auth`, `--import-dsh-key`, set DEEPSEEK_API_KEY, or use `--assistant-backend dsh`",
        source_path.display()
    );
    None
}

fn is_stdin_tty() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::isatty(libc::STDIN_FILENO) != 0 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn save_authorized_key(path: &Path, key: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let clean: String = key
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && !c.is_control())
        .collect();
    let payload = format!("DEEPSEEK_API_KEY={clean}\n");
    let Some(parent) = path.parent() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid auth path"));
    };
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(payload.as_bytes())?;
    tmp.flush()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn discover_dsh_key() -> Option<(PathBuf, String)> {
    let mut dsh_dirs = Vec::new();
    if let Ok(dsh_home) = std::env::var("DSH_HOME") {
        let t = dsh_home.trim();
        if !t.is_empty() {
            dsh_dirs.push(PathBuf::from(t));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let t = home.trim();
        if !t.is_empty() {
            dsh_dirs.push(PathBuf::from(t).join(".dsh"));
        }
    }

    for dir in dsh_dirs {
        let yaml_path = dir.join(".credentials.yaml");
        if let Ok(content) = fs::read_to_string(&yaml_path) {
            if let Some(k) = parse_credentials_yaml_key(&content) {
                return Some((yaml_path, k));
            }
        }
        let env_path = dir.join(".env");
        if let Ok(content) = fs::read_to_string(&env_path) {
            if let Some(k) = parse_env_key(&content) {
                return Some((env_path, k));
            }
        }
    }
    None
}

pub fn parse_env_key(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cleaned = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        if let Some(rest) = cleaned.strip_prefix("DEEPSEEK_API_KEY=") {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// Parses `DEEPSEEK_API_KEY` from `~/.dsh/.credentials.yaml` (supports `refs:\n  DEEPSEEK_API_KEY: ...`
/// as well as top-level `DEEPSEEK_API_KEY: ...`, with optional quotes or inline comments).
pub fn parse_credentials_yaml_key(content: &str) -> Option<String> {
    let mut in_key_block = false;
    for raw_line in content.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("DEEPSEEK_API_KEY:") {
            let val_part = rest.split('#').next().unwrap_or("").trim();
            let val = val_part.trim_matches('"').trim_matches('\'').trim();
            if !val.is_empty() && val != "|" && val != ">" {
                return Some(val.to_string());
            }
            in_key_block = true;
            continue;
        }
        if in_key_block {
            if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') {
                in_key_block = false;
                continue;
            }
            if let Some(rest) = trimmed
                .strip_prefix("value:")
                .or_else(|| trimmed.strip_prefix("secret:"))
                .or_else(|| trimmed.strip_prefix("apiKey:"))
            {
                let val_part = rest.split('#').next().unwrap_or("").trim();
                let val = val_part.trim_matches('"').trim_matches('\'').trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_credentials_yaml_refs_and_nested_value() {
        let yaml1 = "refs:\n  DEEPSEEK_API_KEY: \"sk-test-1234567890\" # comment\n";
        assert_eq!(
            parse_credentials_yaml_key(yaml1).as_deref(),
            Some("sk-test-1234567890")
        );

        let yaml2 = "refs:\n  DEEPSEEK_API_KEY:\n    value: 'sk-nested-987654'\n";
        assert_eq!(
            parse_credentials_yaml_key(yaml2).as_deref(),
            Some("sk-nested-987654")
        );

        let yaml_empty = "refs:\n  DEEPSEEK_API_KEY:\nother: 123\n";
        assert_eq!(parse_credentials_yaml_key(yaml_empty), None);
    }

    #[test]
    fn parses_env_key() {
        let env = "# comment\nexport DEEPSEEK_API_KEY='sk-env-123'\n";
        assert_eq!(parse_env_key(env).as_deref(), Some("sk-env-123"));
    }
}
