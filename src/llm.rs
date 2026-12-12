use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Clone)]
pub struct DeepSeekClient {
    api_key: Option<String>,
    base_url: String,
    model: String,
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
    pub fn from_env() -> Self {
        let api_key = resolve_api_key();
        let base_url = std::env::var("DEEPSEEK_BASE_URL")
            .ok()
            .filter(|s| {
                let t = s.trim();
                (t.starts_with("https://") || t.starts_with("http://"))
                    && !t.chars().any(|c| c.is_whitespace() || c.is_control())
            })
            .unwrap_or_else(|| "https://api.deepseek.com".to_string())
            .trim_end_matches('/')
            .to_string();
        let model = std::env::var("DEEPSEEK_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "deepseek-flash".to_string());

        Self {
            api_key,
            base_url,
            model,
        }
    }

    #[cfg(test)]
    pub fn disabled() -> Self {
        Self {
            api_key: None,
            base_url: "https://api.deepseek.com".to_string(),
            model: "deepseek-flash".to_string(),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.as_deref().map(|k| !k.is_empty()).unwrap_or(false)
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
        let Some(api_key) = self.api_key.as_deref().filter(|k| !k.is_empty()) else {
            return Err(
                "AI 助手未配置 DEEPSEEK_API_KEY（请设置环境变量或 ~/.dsh/.env）".to_string(),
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

        // Pass Authorization header via a 0600 temporary config file so the key never appears in ps/argv.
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
        let mut cmd = Command::new("curl");
        cmd.kill_on_drop(true)
            .arg("-sS")
            .arg("--proto")
            .arg("=http,https")
            .arg("--connect-timeout")
            .arg("10")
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
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 curl 请求失败: {e}"))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(&body_bytes).await;
            let _ = stdin.shutdown().await;
        }

        let output = child
            .wait_with_output()
            .await
            .map_err(|e| format!("等待 LLM 响应失败: {e}"))?;
        drop(cfg_file);

        if !output.status.success() {
            let err_txt = String::from_utf8_lossy(&output.stderr);
            return Err(format!("LLM 网络请求失败: {}", err_txt.trim()));
        }

        let raw_stdout = String::from_utf8_lossy(&output.stdout);
        let (resp_body, status_str) = raw_stdout
            .rsplit_once('\n')
            .unwrap_or((raw_stdout.as_ref(), "000"));
        let status_code: u16 = status_str.trim().parse().unwrap_or(0);

        if !(200..300).contains(&status_code) {
            let preview: String = resp_body.chars().take(240).collect();
            return Err(format!("LLM 接口返回 HTTP {status_code}: {preview}"));
        }

        let parsed: ApiResponse = serde_json::from_str(resp_body)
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

fn resolve_api_key() -> Option<String> {
    if let Ok(v) = std::env::var("DEEPSEEK_API_KEY") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let mut candidates = Vec::new();
    if let Ok(dsh_home) = std::env::var("DSH_HOME") {
        if !dsh_home.trim().is_empty() {
            candidates.push(PathBuf::from(dsh_home.trim()).join(".env"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            candidates.push(PathBuf::from(home).join(".dsh").join(".env"));
        }
    }
    for env_path in candidates {
        let Ok(content) = std::fs::read_to_string(env_path) else {
            continue;
        };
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
    }
    None
}
