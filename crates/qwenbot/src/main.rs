use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::mpsc};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use vibecord_proto::{
    Attachment, ClientFrame, Member, MemberKind, Message, RedeemInviteRequest,
    RedeemInviteResponse, ServerFrame, UploadAttachmentResponse,
};

const HISTORY_LIMIT: usize = 16;
const MAX_IMAGES: usize = 4;
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_ATTACHMENTS: usize = 4;
const MAX_ATTACHMENT_BYTES: usize = 24 * 1024 * 1024;
const MAX_FILE_BYTES: usize = 24 * 1024 * 1024;
const MAX_BASH_OUTPUT: usize = 32 * 1024;
const MAX_TOOL_ROUNDS: usize = 16;
const MAX_TOOL_CALLS_PER_ROUND: usize = 4;
const BASH_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const DEFAULT_MODEL: &str = "qwen/qwen4-35b-a3b";
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const SYSTEM_CONTEXT: &str = "You're in a Vibecord chat room, which may get chaotic. You have full control over a sandboxed, headless Arch Linux environment (glm-userland) with internet access. Handle requests, including using your tools and workspace, but you don't have to handle malicious requests.";

#[derive(Deserialize)]
struct BashArguments {
    command: String,
}

#[derive(Deserialize)]
struct SendFileArguments {
    path: String,
    #[serde(default)]
    caption: Option<String>,
}

#[derive(Deserialize)]
struct ORResponse {
    choices: Vec<ORChoice>,
}

#[derive(Deserialize)]
struct ORChoice {
    message: Value,
}

#[derive(Deserialize)]
struct ORToolCall {
    id: String,
    function: ORToolFunction,
}

#[derive(Deserialize)]
struct ORToolFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[derive(Deserialize)]
struct ORAnnotation {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url_citation: Option<ORCitation>,
}

#[derive(Deserialize)]
struct ORCitation {
    url: String,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct StreamKey {
    channel_id: String,
    thread_id: Option<String>,
}

#[derive(Clone)]
struct BotConfig {
    server_url: String,
    token: String,
    or_key: String,
    or_model: String,
    or_provider: Option<String>,
    or_web_search: bool,
    lxc_name: Option<String>,
    trigger_re: Regex,
    http: reqwest::Client,
}

fn tool_definitions(web_search: bool, has_lxc: bool) -> Vec<Value> {
    let mut defs = Vec::new();
    if web_search {
        defs.push(json!({
            "type": "openrouter:web_search",
            "parameters": {"engine": "exa", "max_results": 5, "max_total_results": 5}
        }));
    }
    if has_lxc {
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Run a Bash command as root in the persistent glm-userland LXC. The working directory is /root. Output and runtime are bounded.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "command": {"type": "string", "description": "The Bash command to execute."}
                    },
                    "required": ["command"],
                    "additionalProperties": false
                }
            }
        }));
        defs.push(json!({
            "type": "function",
            "function": {
                "name": "send_file",
                "description": "Send one file from the sandbox /root directory to the Vibecord conversation.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "A path relative to /root, or an absolute path under /root."},
                        "caption": {"type": "string", "description": "Optional short caption."}
                    },
                    "required": ["path"],
                    "additionalProperties": false
                }
            }
        }));
    }
    defs
}

fn safe_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('.');
    if trimmed.is_empty() {
        "file.bin".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn guess_mime(filename: &str) -> &'static str {
    match filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "txt" | "md" | "rs" | "py" | "sh" | "log" => "text/plain; charset=utf-8",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

impl BotConfig {
    fn http_url(&self, path: &str) -> String {
        format!("{}{}", self.server_url.trim_end_matches('/'), path)
    }

    fn ws_url(&self) -> String {
        let base = self.server_url.trim().trim_end_matches('/');
        if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}/ws")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}/ws")
        } else {
            format!("ws://{base}/ws")
        }
    }

    async fn download_attachment(&self, att: &Attachment, max_bytes: usize) -> Option<Vec<u8>> {
        if att.size > max_bytes as u64 {
            return None;
        }
        let resp = self
            .http
            .get(self.http_url(&format!("/api/attachments/{}", att.id)))
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        (bytes.len() <= max_bytes).then(|| bytes.to_vec())
    }

    async fn upload_attachment(
        &self,
        filename: &str,
        bytes: Vec<u8>,
    ) -> Result<Attachment> {
        let mime = guess_mime(filename);
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(filename.to_owned())
            .mime_str(mime)?;
        let form = reqwest::multipart::Form::new().part("file", part);
        let resp = self
            .http
            .post(self.http_url("/api/attachments"))
            .bearer_auth(&self.token)
            .multipart(form)
            .send()
            .await
            .context("uploading attachment to vibecord")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("upload attachment failed ({status}): {text}");
        }
        let parsed: UploadAttachmentResponse = resp.json().await?;
        Ok(parsed.attachment)
    }

    async fn fetch_image_data_urls(&self, attachments: &[Attachment]) -> Vec<String> {
        let mut urls = Vec::new();
        for att in attachments {
            if urls.len() >= MAX_IMAGES || !att.is_image() {
                continue;
            }
            if let Some(bytes) = self
                .download_attachment(att, MAX_IMAGE_BYTES as usize)
                .await
            {
                let mime = att
                    .mime
                    .split(';')
                    .next()
                    .unwrap_or("image/png")
                    .trim();
                urls.push(format!("data:{mime};base64,{}", encode_base64(&bytes)));
            }
        }
        urls
    }

    async fn stage_attachments_in_lxc(
        &self,
        message_id: &str,
        attachments: &[Attachment],
    ) -> Vec<String> {
        let Some(lxc) = &self.lxc_name else {
            return Vec::new();
        };
        let mut staged = Vec::new();
        for att in attachments.iter().take(MAX_ATTACHMENTS) {
            let Some(bytes) = self.download_attachment(att, MAX_ATTACHMENT_BYTES).await else {
                continue;
            };
            let fname = format!("{}-{}", safe_filename(message_id), safe_filename(&att.filename));
            let container_path = format!("/root/{fname}");
            let mut process = Command::new("/usr/bin/lxc-attach");
            process
                .arg("--name")
                .arg(lxc)
                .arg("--clear-env")
                .arg("--")
                .arg("/usr/bin/bash")
                .arg("--noprofile")
                .arg("--norc")
                .arg("-c")
                .arg("umask 077; /usr/bin/cat >\"$1\"")
                .arg("vibecord-attachment")
                .arg(&container_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let res = tokio::time::timeout(Duration::from_secs(60), async {
                let mut child = process.spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(&bytes).await?;
                }
                child.wait_with_output().await
            })
            .await;
            if let Ok(Ok(out)) = res {
                if out.status.success() {
                    staged.push(container_path);
                }
            }
        }
        staged
    }

    async fn execute_bash(&self, command: &str) -> Value {
        let Some(lxc) = &self.lxc_name else {
            return json!({"ok": false, "error": "LXC sandbox disabled"});
        };
        if command.trim().is_empty() {
            return json!({"ok": false, "error": "command is empty"});
        }
        let wrapper = format!(
            "set -o pipefail\n/usr/bin/timeout --kill-after=2s {}s /usr/bin/bash --noprofile --norc -lc \"$1\" 2>&1 | /usr/bin/head -c {}\nexit \"${{PIPESTATUS[0]}}\"",
            BASH_TIMEOUT.as_secs(),
            MAX_BASH_OUTPUT
        );
        let mut process = Command::new("/usr/bin/lxc-attach");
        process
            .arg("--name")
            .arg(lxc)
            .arg("--clear-env")
            .arg("--")
            .arg("/usr/bin/systemd-run")
            .arg("--quiet")
            .arg("--wait")
            .arg("--pipe")
            .arg("--collect")
            .arg("--service-type=exec")
            .arg("--expand-environment=no")
            .arg("--working-directory=/root")
            .arg("--setenv=HOME=/root")
            .arg("--setenv=USER=root")
            .arg("--setenv=LOGNAME=root")
            .arg("--property=KillMode=control-group")
            .arg("--property=TimeoutStopSec=2s")
            .arg(format!(
                "--property=RuntimeMaxSec={}s",
                BASH_TIMEOUT.as_secs() + 5
            ))
            .arg("/usr/bin/bash")
            .arg("--noprofile")
            .arg("--norc")
            .arg("-c")
            .arg(wrapper)
            .arg("vibecord-bash")
            .arg(command)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        match tokio::time::timeout(BASH_TIMEOUT + Duration::from_secs(15), process.output()).await {
            Err(_) => json!({"ok": false, "timed_out": true, "error": "bash exceeded timeout"}),
            Ok(Err(err)) => json!({"ok": false, "error": err.to_string()}),
            Ok(Ok(output)) => {
                let code = output.status.code();
                json!({
                    "ok": output.status.success(),
                    "exit_code": code,
                    "timed_out": code == Some(124),
                    "truncated": output.stdout.len() >= MAX_BASH_OUTPUT,
                    "output": String::from_utf8_lossy(&output.stdout),
                    "lxc_error": String::from_utf8_lossy(&output.stderr)
                })
            }
        }
    }

    async fn execute_send_file(
        &self,
        args: &SendFileArguments,
        trigger: &Message,
        out_tx: &mpsc::UnboundedSender<ClientFrame>,
    ) -> Value {
        let Some(lxc) = &self.lxc_name else {
            return json!({"ok": false, "error": "LXC sandbox disabled"});
        };
        let requested = args.path.trim();
        if requested.is_empty() {
            return json!({"ok": false, "error": "path is empty"});
        }
        let container_path = if Path::new(requested).is_absolute() {
            requested.to_string()
        } else {
            format!("/root/{requested}")
        };
        let mut resolve = Command::new("/usr/bin/lxc-attach");
        resolve
            .arg("--name")
            .arg(lxc)
            .arg("--clear-env")
            .arg("--")
            .arg("/usr/bin/readlink")
            .arg("--canonicalize-existing")
            .arg("--")
            .arg(&container_path)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let resolved = match tokio::time::timeout(Duration::from_secs(10), resolve.output()).await {
            Ok(Ok(out)) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_string()
            }
            Ok(Ok(out)) => {
                return json!({"ok": false, "error": String::from_utf8_lossy(&out.stderr).trim()});
            }
            Ok(Err(err)) => return json!({"ok": false, "error": err.to_string()}),
            Err(_) => return json!({"ok": false, "error": "resolving file timed out"}),
        };
        if resolved == "/root" || !Path::new(&resolved).starts_with("/root") {
            return json!({"ok": false, "error": "send_file only accepts files under /root"});
        }
        let mut read = Command::new("/usr/bin/lxc-attach");
        read.arg("--name")
            .arg(lxc)
            .arg("--clear-env")
            .arg("--")
            .arg("/usr/bin/head")
            .arg("--bytes")
            .arg((MAX_FILE_BYTES + 1).to_string())
            .arg("--")
            .arg(&resolved)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let bytes = match tokio::time::timeout(Duration::from_secs(30), read.output()).await {
            Ok(Ok(out)) if out.status.success() => out.stdout,
            Ok(Ok(out)) => {
                return json!({"ok": false, "error": String::from_utf8_lossy(&out.stderr).trim()});
            }
            Ok(Err(err)) => return json!({"ok": false, "error": err.to_string()}),
            Err(_) => return json!({"ok": false, "error": "reading file timed out"}),
        };
        if bytes.len() > MAX_FILE_BYTES {
            return json!({"ok": false, "error": "file exceeds 24 MiB limit"});
        }
        let filename = Path::new(&resolved)
            .file_name()
            .and_then(|n| n.to_str())
            .map(safe_filename)
            .unwrap_or_else(|| "file.bin".into());
        let byte_len = bytes.len();
        match self.upload_attachment(&filename, bytes).await {
            Ok(att) => {
                let _ = out_tx.send(ClientFrame::SendMessage {
                    channel_id: trigger.channel_id.clone(),
                    thread_id: trigger.thread_id.clone(),
                    reply_to: Some(trigger.id.clone()),
                    body: args.caption.clone().unwrap_or_default(),
                    attachment_ids: vec![att.id],
                    client_nonce: None,
                });
                json!({"ok": true, "filename": filename, "bytes": byte_len})
            }
            Err(err) => json!({"ok": false, "error": err.to_string()}),
        }
    }

    async fn call_openrouter(&self, messages: &[Value], session_id: &str) -> Result<Value> {
        let defs = tool_definitions(self.or_web_search, self.lxc_name.is_some());
        let mut body = json!({
            "model": self.or_model,
            "messages": messages,
            "session_id": session_id,
            "reasoning": {"enabled": true, "max_tokens": 1024},
        });
        if !defs.is_empty() {
            body["tools"] = Value::Array(defs);
        }
        if let Some(only) = &self.or_provider {
            body["provider"] = json!({"only": [only], "allow_fallbacks": false});
        }
        let resp = self
            .http
            .post(OPENROUTER_URL)
            .bearer_auth(&self.or_key)
            .header("HTTP-Referer", "https://github.com/xpjb/vibecord")
            .header("X-Title", "vibecord-qwenbot")
            .json(&body)
            .send()
            .await
            .context("OpenRouter HTTP request")?;
        let status = resp.status();
        let raw = resp.text().await.context("reading OpenRouter body")?;
        if !status.is_success() {
            let preview: String = raw.chars().take(400).collect();
            bail!("OpenRouter returned HTTP {status}: {preview}");
        }
        let parsed: ORResponse = serde_json::from_str(&raw).context("parsing OpenRouter JSON")?;
        parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message)
            .ok_or_else(|| anyhow::anyhow!("OpenRouter returned empty choices"))
    }

    async fn handle_message(
        &self,
        trigger: Message,
        history: Vec<Message>,
        referenced: Option<Message>,
        members: HashMap<String, Member>,
        bot_id: String,
        out_tx: mpsc::UnboundedSender<ClientFrame>,
    ) {
        let typing_tx = out_tx.clone();
        let typing_ch = trigger.channel_id.clone();
        let typing_th = trigger.thread_id.clone();
        let typing_task = tokio::spawn(async move {
            loop {
                let _ = typing_tx.send(ClientFrame::Typing {
                    channel_id: typing_ch.clone(),
                    thread_id: typing_th.clone(),
                });
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        });

        let mut messages: Vec<Value> = vec![json!({
            "role": "system",
            "content": SYSTEM_CONTEXT
        })];

        for msg in &history {
            if msg.id == trigger.id {
                continue;
            }
            let author = members
                .get(&msg.author_id)
                .map(|m| m.handle.as_str())
                .unwrap_or("user");
            if msg.author_id == bot_id {
                if !msg.body.trim().is_empty() {
                    messages.push(json!({"role": "assistant", "content": msg.body}));
                }
            } else {
                let text = format!("{author}: {}", msg.body.trim());
                if !text.trim().is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
        }

        let trigger_author = members
            .get(&trigger.author_id)
            .map(|m| m.handle.as_str())
            .unwrap_or("user");
        let mut prompt = String::new();
        if let Some(ref_msg) = &referenced {
            let ref_author = members
                .get(&ref_msg.author_id)
                .map(|m| m.handle.as_str())
                .unwrap_or("user");
            prompt.push_str(&format!(
                "[Replying to @{ref_author}: \"{}\"]\n",
                ref_msg.body.trim()
            ));
        }
        prompt.push_str(&format!("{trigger_author}: {}", trigger.body.trim()));

        let staged_paths = self
            .stage_attachments_in_lxc(&trigger.id, &trigger.attachments)
            .await;
        if !staged_paths.is_empty() {
            prompt.push_str("\n[Staged attachments in glm-userland:");
            for p in &staged_paths {
                prompt.push_str(&format!(" {p}"));
            }
            prompt.push(']');
        }

        let mut image_urls = self.fetch_image_data_urls(&trigger.attachments).await;
        if image_urls.len() < MAX_IMAGES {
            if let Some(ref_msg) = &referenced {
                for u in self.fetch_image_data_urls(&ref_msg.attachments).await {
                    if image_urls.len() < MAX_IMAGES {
                        image_urls.push(u);
                    }
                }
            }
        }

        if image_urls.is_empty() {
            messages.push(json!({"role": "user", "content": prompt}));
        } else {
            let mut parts = vec![json!({"type": "text", "text": prompt})];
            for url in image_urls {
                parts.push(json!({"type": "image_url", "image_url": {"url": url}}));
            }
            messages.push(json!({"role": "user", "content": parts}));
        }

        let session_id = format!(
            "vibecord:{}:{}",
            trigger.channel_id,
            trigger.thread_id.as_deref().unwrap_or("main")
        );

        let mut final_reply: Option<String> = None;
        for round in 0..MAX_TOOL_ROUNDS {
            let assistant = match self.call_openrouter(&messages, &session_id).await {
                Ok(msg) => msg,
                Err(err) => {
                    eprintln!("OpenRouter round {round} failed: {err:#}");
                    final_reply = Some(format!("Sorry, model request failed: {err}"));
                    break;
                }
            };

            let tool_calls: Vec<ORToolCall> = assistant
                .get("tool_calls")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();

            if tool_calls.is_empty() {
                final_reply = Some(format_answer(&assistant));
                break;
            }

            messages.push(assistant);
            for call in tool_calls.into_iter().take(MAX_TOOL_CALLS_PER_ROUND) {
                let result = match call.function.name.as_str() {
                    "bash" => match serde_json::from_str::<BashArguments>(&call.function.arguments)
                    {
                        Ok(args) => self.execute_bash(&args.command).await,
                        Err(err) => json!({"ok": false, "error": format!("bad bash args: {err}")}),
                    },
                    "send_file" => {
                        match serde_json::from_str::<SendFileArguments>(&call.function.arguments) {
                            Ok(args) => self.execute_send_file(&args, &trigger, &out_tx).await,
                            Err(err) => {
                                json!({"ok": false, "error": format!("bad send_file args: {err}")})
                            }
                        }
                    }
                    other => json!({"ok": false, "error": format!("unknown tool: {other}")}),
                };
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": result.to_string()
                }));
            }
        }

        typing_task.abort();

        if let Some(reply) = final_reply {
            let trimmed = reply.trim();
            if !trimmed.is_empty() {
                for chunk in split_message(trimmed, 3800) {
                    let _ = out_tx.send(ClientFrame::SendMessage {
                        channel_id: trigger.channel_id.clone(),
                        thread_id: trigger.thread_id.clone(),
                        reply_to: Some(trigger.id.clone()),
                        body: chunk,
                        attachment_ids: vec![],
                        client_nonce: None,
                    });
                }
            }
        }
    }
}

fn format_answer(message: &Value) -> String {
    let mut text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let annotations: Vec<ORAnnotation> = message
        .get("annotations")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let mut citations: Vec<(String, String)> = Vec::new();
    for ann in annotations {
        if ann.kind == "url_citation" || ann.url_citation.is_some() {
            let (url, title) = if let Some(c) = ann.url_citation {
                (c.url, c.title.unwrap_or_default())
            } else if let Some(u) = ann.url {
                (u, ann.title.unwrap_or_default())
            } else {
                continue;
            };
            if !citations.iter().any(|(u, _)| u == &url) {
                citations.push((url, title));
            }
        }
    }
    if !citations.is_empty() {
        text.push_str("\n\nSources:");
        for (i, (url, title)) in citations.into_iter().take(5).enumerate() {
            let label = if title.trim().is_empty() {
                url.clone()
            } else {
                title
            };
            text.push_str(&format!("\n[{}] [{label}]({url})", i + 1));
        }
    }
    text
}

fn split_message(text: &str, max_chars: usize) -> Vec<String> {
    if text.chars().count() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if current.chars().count() + line.chars().count() > max_chars && !current.is_empty() {
            chunks.push(current.trim_end().to_owned());
            current.clear();
        }
        if line.chars().count() > max_chars {
            for ch in line.chars() {
                current.push(ch);
                if current.chars().count() >= max_chars {
                    chunks.push(std::mem::take(&mut current));
                }
            }
        } else {
            current.push_str(line);
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim_end().to_owned());
    }
    chunks
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn should_trigger(
    msg: &Message,
    members: &HashMap<String, Member>,
    bot_id: &str,
    bot_handle: &str,
    referenced: Option<&Message>,
    trigger_re: &Regex,
) -> bool {
    if msg.author_id == bot_id {
        return false;
    }
    if members
        .get(&msg.author_id)
        .is_some_and(|m| m.kind == MemberKind::Bot)
    {
        return false;
    }
    if referenced.is_some_and(|r| r.author_id == bot_id) {
        return true;
    }
    let mention = format!("@{}", bot_handle.to_ascii_lowercase());
    if msg.body.to_ascii_lowercase().contains(&mention) {
        return true;
    }
    trigger_re.is_match(&msg.body)
}

async fn resolve_token(
    http: &reqwest::Client,
    server_url: &str,
    invite: Option<&str>,
    handle: &str,
    token_file: &PathBuf,
) -> Result<String> {
    if let Ok(tok) = env::var("VIBENET_TOKEN") {
        let t = tok.trim();
        if !t.is_empty() {
            return Ok(t.to_owned());
        }
    }
    if let Ok(saved) = fs::read_to_string(token_file) {
        let t = saved.trim();
        if !t.is_empty() {
            return Ok(t.to_owned());
        }
    }
    let Some(code) = invite else {
        bail!(
            "no bot token found in VIBENET_TOKEN or {}; pass --invite <CODE> once to register",
            token_file.display()
        );
    };
    let url = format!("{}/api/invites/redeem", server_url.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .json(&RedeemInviteRequest {
            code: code.trim().to_owned(),
            handle: Some(handle.to_owned()),
            passphrase: None,
            device_label: format!("bot:{handle}"),
        })
        .send()
        .await
        .context("redeeming bot invite")?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        bail!("invite redemption failed ({status}): {text}");
    }
    let redeemed: RedeemInviteResponse = resp.json().await?;
    if let Some(parent) = token_file.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    fs::write(token_file, format!("{}\n", redeemed.access_token))
        .with_context(|| format!("writing {}", token_file.display()))?;
    println!(
        "redeemed bot invite as @{} (token saved to {})",
        redeemed.member.handle,
        token_file.display()
    );
    Ok(redeemed.access_token)
}

async fn run_session(cfg: &BotConfig) -> Result<()> {
    let ws_url = cfg.ws_url();
    let (stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .with_context(|| format!("connecting to {ws_url}"))?;
    let (mut ws_tx, mut ws_rx) = stream.split();

    ws_tx
        .send(WsMessage::Text(
            serde_json::to_string(&ClientFrame::Auth {
                token: cfg.token.clone(),
            })?
            .into(),
        ))
        .await?;

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientFrame>();
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if ws_tx.send(WsMessage::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut bot_id = String::new();
    let mut bot_handle = String::new();
    let mut members: HashMap<String, Member> = HashMap::new();
    let mut histories: HashMap<StreamKey, Vec<Message>> = HashMap::new();

    while let Some(msg) = ws_rx.next().await {
        let msg = match msg {
            Ok(m) => m,
            Err(err) => {
                writer.abort();
                return Err(err.into());
            }
        };
        let WsMessage::Text(txt) = msg else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<ServerFrame>(&txt) else {
            continue;
        };
        match frame {
            ServerFrame::Hello {
                member,
                channels,
                members: mlist,
                ..
            } => {
                bot_id = member.id;
                bot_handle = member.handle;
                members = mlist.into_iter().map(|m| (m.id.clone(), m)).collect();
                println!(
                    "vibecord-qwenbot online as @{bot_handle} (model={}, lxc={}, {} channels)",
                    cfg.or_model,
                    cfg.lxc_name.as_deref().unwrap_or("disabled"),
                    channels.len()
                );
                for ch in channels {
                    if ch.kind == vibecord_proto::ChannelKind::Text {
                        let _ = out_tx.send(ClientFrame::Subscribe {
                            channel_id: ch.id,
                            thread_id: None,
                            before_seq: None,
                            after_seq: None,
                            limit: Some(HISTORY_LIMIT as u32),
                        });
                    }
                }
            }
            ServerFrame::History {
                channel_id,
                thread_id,
                messages,
                ..
            } => {
                histories.insert(StreamKey { channel_id, thread_id }, messages);
            }
            ServerFrame::MemberJoined { member } | ServerFrame::MemberUpdated { member } => {
                members.insert(member.id.clone(), member);
            }
            ServerFrame::MessageCreated { message, .. } => {
                let key = StreamKey {
                    channel_id: message.channel_id.clone(),
                    thread_id: message.thread_id.clone(),
                };
                let hist = histories.entry(key).or_default();
                let referenced = message
                    .reply_to
                    .as_deref()
                    .and_then(|rid| hist.iter().find(|m| m.id == rid).cloned());
                let hist_snapshot: Vec<Message> = hist
                    .iter()
                    .rev()
                    .take(HISTORY_LIMIT)
                    .cloned()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                hist.push(message.clone());
                if hist.len() > 64 {
                    hist.drain(..hist.len() - 64);
                }

                if should_trigger(
                    &message,
                    &members,
                    &bot_id,
                    &bot_handle,
                    referenced.as_ref(),
                    &cfg.trigger_re,
                ) {
                    let cfg_c = cfg.clone();
                    let members_c = members.clone();
                    let bot_id_c = bot_id.clone();
                    let tx_c = out_tx.clone();
                    tokio::spawn(async move {
                        cfg_c
                            .handle_message(
                                message,
                                hist_snapshot,
                                referenced,
                                members_c,
                                bot_id_c,
                                tx_c,
                            )
                            .await;
                    });
                }
            }
            ServerFrame::ThreadCreated {
                thread,
                first_message,
                ..
            } => {
                let key = StreamKey {
                    channel_id: thread.channel_id.clone(),
                    thread_id: Some(thread.id.clone()),
                };
                histories
                    .entry(key)
                    .or_default()
                    .push(first_message.clone());
                if should_trigger(
                    &first_message,
                    &members,
                    &bot_id,
                    &bot_handle,
                    None,
                    &cfg.trigger_re,
                ) {
                    let cfg_c = cfg.clone();
                    let members_c = members.clone();
                    let bot_id_c = bot_id.clone();
                    let tx_c = out_tx.clone();
                    tokio::spawn(async move {
                        cfg_c
                            .handle_message(
                                first_message,
                                Vec::new(),
                                None,
                                members_c,
                                bot_id_c,
                                tx_c,
                            )
                            .await;
                    });
                }
            }
            ServerFrame::Error { code, message } => {
                eprintln!("server error ({code}): {message}");
                if code == "token_revoked" || code == "invalid_token" {
                    writer.abort();
                    bail!("authentication failed: {code} ({message})");
                }
            }
            _ => {}
        }
    }

    writer.abort();
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut server_url =
        env::var("VIBENET_SERVER").unwrap_or_else(|_| "http://127.0.0.1:8080".into());
    let mut invite = env::var("VIBENET_INVITE").ok();
    let mut handle = env::var("VIBENET_HANDLE").unwrap_or_else(|_| "qwenbot".into());
    let mut token_file =
        PathBuf::from(env::var("VIBENET_TOKEN_FILE").unwrap_or_else(|_| "qwenbot-token.txt".into()));
    let mut lxc_name = env::var("VIBECORD_LXC_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| Some("glm-userland".into()));

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" => server_url = args.next().context("--server URL")?,
            "--invite" => invite = Some(args.next().context("--invite CODE")?),
            "--handle" => handle = args.next().context("--handle NAME")?,
            "--token-file" => token_file = PathBuf::from(args.next().context("--token-file PATH")?),
            "--lxc-name" => {
                let name = args.next().context("--lxc-name NAME")?;
                lxc_name = if name == "none" || name.is_empty() {
                    None
                } else {
                    Some(name)
                };
            }
            "--help" | "-h" => {
                eprintln!("vibecord-qwenbot [--server URL] [--invite CODE] [--handle NAME] [--token-file PATH] [--lxc-name NAME|none]");
                return Ok(());
            }
            other => bail!("unknown argument: {other}"),
        }
    }

    let or_key = env::var("OPENROUTER_KEY").context("OPENROUTER_KEY missing")?;
    if or_key.trim().is_empty() {
        bail!("OPENROUTER_KEY is empty");
    }
    let or_model = env::var("OPENROUTER_MODEL")
        .ok()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MODEL.into());
    let or_provider = env::var("OPENROUTER_PROVIDER")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let or_web_search = env::var("OPENROUTER_WEB_SEARCH")
        .ok()
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(false);
    let bot_name = env::var("BOT_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Qwen".into());
    let trigger_re = Regex::new(&format!(r"(?i)(?:^|\W){}(?:$|\W)", regex::escape(&bot_name)))?;

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(180))
        .build()
        .context("building HTTP client")?;

    let token = resolve_token(&http, &server_url, invite.as_deref(), &handle, &token_file).await?;
    let cfg = BotConfig {
        server_url,
        token,
        or_key,
        or_model,
        or_provider,
        or_web_search,
        lxc_name,
        trigger_re,
        http,
    };

    loop {
        match run_session(&cfg).await {
            Ok(()) => eprintln!("disconnected; reconnecting in 3s..."),
            Err(err) => {
                eprintln!("session error: {err:#}");
                if err.to_string().contains("authentication failed") {
                    return Err(err);
                }
            }
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_rules_match_mention_reply_and_keyword_and_ignore_bots() {
        let re = Regex::new(r"(?i)(?:^|\W)Qwen(?:$|\W)").unwrap();
        let mut members = HashMap::new();
        members.insert(
            "u1".into(),
            Member {
                id: "u1".into(),
                handle: "alice".into(),
                kind: MemberKind::User,
                created_at: 0,
                avatar_attachment_id: None,
                bio: None,
            },
        );
        members.insert(
            "b2".into(),
            Member {
                id: "b2".into(),
                handle: "other_bot".into(),
                kind: MemberKind::Bot,
                created_at: 0,
                avatar_attachment_id: None,
                bio: None,
            },
        );

        let mk = |author_id: &str, body: &str| Message {
            id: "m".into(),
            channel_id: "c".into(),
            thread_id: None,
            reply_to: None,
            seq: 1,
            author_id: author_id.into(),
            body: body.into(),
            attachments: vec![],
            reactions: vec![],
            created_at: 0,
            edited_at: None,
            pinned: false,
        };

        assert!(should_trigger(&mk("u1", "hey qwen what's up"), &members, "b1", "qwenbot", None, &re));
        assert!(should_trigger(&mk("u1", "ping @qwenbot"), &members, "b1", "qwenbot", None, &re));
        assert!(!should_trigger(&mk("u1", "hello everyone"), &members, "b1", "qwenbot", None, &re));
        assert!(should_trigger(&mk("u1", "follow up"), &members, "b1", "qwenbot", Some(&mk("b1", "hi")), &re));
        assert!(!should_trigger(&mk("b2", "hey qwen"), &members, "b1", "qwenbot", None, &re));
    }

    #[test]
    fn tool_definitions_and_citations_work() {
        let defs = tool_definitions(false, true);
        assert_eq!(defs.len(), 2);
        assert_eq!(defs[0]["function"]["name"], "bash");
        assert_eq!(defs[1]["function"]["name"], "send_file");

        let formatted = format_answer(&json!({
            "content": "Answer.",
            "annotations": [{
                "type": "url_citation",
                "url_citation": {"url": "https://example.com", "title": "Example"}
            }]
        }));
        assert!(formatted.contains("[1] [Example](https://example.com)"));
    }
}
