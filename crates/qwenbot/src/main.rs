use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    env, fs,
    path::PathBuf,
    time::Duration,
};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use vibenet_proto::{
    Attachment, ClientFrame, Member, MemberKind, Message, RedeemInviteRequest,
    RedeemInviteResponse, ServerFrame,
};

const HISTORY_LIMIT: usize = 10;
const MAX_IMAGES: usize = 4;
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_MODEL: &str = "qwen/qwen3.8-27b";
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/chat/completions";
const SEARCH_INTENT_PATTERN: &str = r"(?i)\b(search(?:ed|es|ing)?|google|latest|current|today|news|trends?)\b|\blook\s+up\b|\b20(?:2[6-9]|[3-9][0-9])\b";
const SYSTEM_PROMPT: &str = "You are Qwen, a helpful assistant replying inside a Vibenet chat channel or forum thread. \
Replies should be concise (under 1500 chars) and match the channel's tone. \
You may receive multiple users' messages interleaved with your own prior replies; \
the most recent message is the one you're being asked to respond to. \
Complete requested web searches before answering and never reply only with a progress status such as Searching.";

#[derive(Serialize)]
struct ORRequest<'a> {
    model: &'a str,
    messages: Vec<ORMessage>,
    max_tokens: u32,
    reasoning: ORReasoning,
    tools: [ORServerTool; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<&'static str>,
    provider: ORProviderPreferences,
}

#[derive(Serialize)]
struct ORReasoning {
    enabled: bool,
}

#[derive(Serialize)]
struct ORProviderPreferences {
    order: [&'static str; 6],
    allow_fallbacks: bool,
    require_parameters: bool,
}

impl ORProviderPreferences {
    fn reliable() -> Self {
        Self {
            order: [
                "coreweave",
                "akashml",
                "phala",
                "venice",
                "reka",
                "chutes",
            ],
            allow_fallbacks: true,
            require_parameters: true,
        }
    }
}

#[derive(Serialize, Clone)]
struct ORMessage {
    role: String,
    content: ORContent,
}

#[derive(Serialize, Clone)]
#[serde(untagged)]
enum ORContent {
    Text(String),
    Parts(Vec<ORContentPart>),
}

#[derive(Serialize, Clone)]
#[serde(tag = "type")]
enum ORContentPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: ORImageUrl },
}

#[derive(Serialize, Clone)]
struct ORImageUrl {
    url: String,
}

#[derive(Serialize)]
struct ORServerTool {
    #[serde(rename = "type")]
    kind: &'static str,
    parameters: ORWebSearchParameters,
}

#[derive(Serialize)]
struct ORWebSearchParameters {
    engine: &'static str,
    max_results: u8,
    max_total_results: u8,
}

impl ORServerTool {
    fn web_search() -> Self {
        Self {
            kind: "openrouter:web_search",
            parameters: ORWebSearchParameters {
                engine: "exa",
                max_results: 5,
                max_total_results: 5,
            },
        }
    }
}

#[derive(Deserialize)]
struct ORResponse {
    choices: Vec<ORChoice>,
    #[serde(default)]
    usage: Option<ORUsage>,
}

#[derive(Deserialize)]
struct ORChoice {
    message: ORRespMessage,
}

#[derive(Deserialize)]
struct ORRespMessage {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    annotations: Vec<ORAnnotation>,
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

#[derive(Deserialize)]
struct ORUsage {
    #[serde(default)]
    server_tool_use: Option<ORServerToolUsage>,
}

#[derive(Deserialize)]
struct ORServerToolUsage {
    #[serde(default)]
    web_search_requests: u32,
}

impl ORAnnotation {
    fn citation(&self) -> Option<(&str, Option<&str>)> {
        if self.kind != "url_citation" {
            return None;
        }
        if let Some(citation) = &self.url_citation {
            return Some((&citation.url, citation.title.as_deref()));
        }
        self.url.as_deref().map(|url| (url, self.title.as_deref()))
    }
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
    trigger_re: Regex,
    search_re: Regex,
    http: reqwest::Client,
}

impl BotConfig {
    async fn handle_message(
        &self,
        msg: Message,
        history: Vec<Message>,
        referenced: Option<Message>,
        members: HashMap<String, Member>,
        bot_id: String,
        out_tx: mpsc::UnboundedSender<ClientFrame>,
    ) {
        let _ = out_tx.send(ClientFrame::Typing {
            channel_id: msg.channel_id.clone(),
            thread_id: msg.thread_id.clone(),
        });

        match self
            .query_openrouter(&msg, &history, referenced.as_ref(), &members, &bot_id)
            .await
        {
            Ok(answer) => {
                for chunk in chunk_msg(&answer, 1900) {
                    let _ = out_tx.send(ClientFrame::SendMessage {
                        channel_id: msg.channel_id.clone(),
                        thread_id: msg.thread_id.clone(),
                        reply_to: Some(msg.id.clone()),
                        body: chunk,
                        attachment_ids: Vec::new(),
                        client_nonce: None,
                    });
                }
            }
            Err(err) => {
                eprintln!("qwenbot error on {}: {err:#}", msg.id);
                let _ = out_tx.send(ClientFrame::SendMessage {
                    channel_id: msg.channel_id.clone(),
                    thread_id: msg.thread_id.clone(),
                    reply_to: Some(msg.id.clone()),
                    body: format!("(qwenbot error: {err})"),
                    attachment_ids: Vec::new(),
                    client_nonce: None,
                });
            }
        }
    }

    async fn query_openrouter(
        &self,
        msg: &Message,
        history: &[Message],
        referenced: Option<&Message>,
        members: &HashMap<String, Member>,
        bot_id: &str,
    ) -> Result<String> {
        let force_web_search = self.search_re.is_match(&msg.body);
        let mut or_messages = vec![ORMessage {
            role: "system".into(),
            content: ORContent::Text(SYSTEM_PROMPT.into()),
        }];

        let current_img_count = accepted_images(&msg.attachments, MAX_IMAGES).len();
        let ref_id = referenced.map(|m| m.id.as_str());
        let mut ref_img_budget = MAX_IMAGES.saturating_sub(current_img_count);
        let mut included_ref = false;

        for hist in history.iter().filter(|m| m.id != msg.id) {
            let budget = if Some(hist.id.as_str()) == ref_id {
                included_ref = true;
                let b = ref_img_budget;
                ref_img_budget = 0;
                b
            } else {
                0
            };
            if let Some(m) = self.to_or_message(hist, members, bot_id, budget).await {
                or_messages.push(m);
            }
        }
        if !included_ref {
            if let Some(reference) = referenced {
                if let Some(m) = self
                    .to_or_message(reference, members, bot_id, ref_img_budget)
                    .await
                {
                    or_messages.push(m);
                }
            }
        }
        if let Some(m) = self.to_or_message(msg, members, bot_id, MAX_IMAGES).await {
            or_messages.push(m);
        }

        let request = ORRequest {
            model: &self.or_model,
            messages: or_messages,
            max_tokens: 1024,
            reasoning: ORReasoning { enabled: false },
            tools: [ORServerTool::web_search()],
            tool_choice: force_web_search.then_some("required"),
            provider: ORProviderPreferences::reliable(),
        };

        let response = self
            .http
            .post(OPENROUTER_URL)
            .bearer_auth(&self.or_key)
            .header("HTTP-Referer", "https://github.com/xpjb/vibenet")
            .header("X-Title", "vibenet-qwenbot")
            .json(&request)
            .send()
            .await
            .context("openrouter request failed")?;
        let status = response.status();
        let body = response
            .text()
            .await
            .context("reading openrouter response failed")?;
        if !status.is_success() {
            bail!(
                "openrouter returned {status}: {}",
                truncate_for_error(&body, 500)
            );
        }
        let parsed: ORResponse =
            serde_json::from_str(&body).context("openrouter response was not valid json")?;

        let searches = parsed
            .usage
            .as_ref()
            .and_then(|u| u.server_tool_use.as_ref())
            .map(|u| u.web_search_requests)
            .unwrap_or(0);
        if searches > 0 {
            println!("message {} used {searches} web search request(s)", msg.id);
        }

        let resp_msg = parsed
            .choices
            .into_iter()
            .next()
            .context("openrouter returned no completion")?
            .message;
        if force_web_search
            && !resp_msg
                .annotations
                .iter()
                .any(|item| item.citation().is_some())
        {
            bail!("openrouter did not complete the requested web search");
        }
        let answer = format_answer(resp_msg);
        if answer.trim().is_empty() {
            bail!("openrouter returned an empty response");
        }
        if is_progress_only(&answer) {
            bail!("openrouter returned a progress message instead of a final answer");
        }
        Ok(answer)
    }

    async fn to_or_message(
        &self,
        message: &Message,
        members: &HashMap<String, Member>,
        bot_id: &str,
        image_limit: usize,
    ) -> Option<ORMessage> {
        let is_assistant = message.author_id == bot_id;
        let imgs = if is_assistant {
            Vec::new()
        } else {
            accepted_images(&message.attachments, image_limit)
        };
        if message.body.trim().is_empty() && imgs.is_empty() {
            return None;
        }
        if is_assistant {
            return Some(ORMessage {
                role: "assistant".into(),
                content: ORContent::Text(message.body.clone()),
            });
        }

        let author = members
            .get(&message.author_id)
            .map(|m| m.handle.as_str())
            .unwrap_or("user");
        let text = if message.body.trim().is_empty() {
            format!("{author}: [attached image]")
        } else {
            format!("{author}: {}", message.body)
        };
        if imgs.is_empty() {
            return Some(ORMessage {
                role: "user".into(),
                content: ORContent::Text(text),
            });
        }

        let mut parts = vec![ORContentPart::Text { text }];
        for att in imgs {
            if let Some(data_url) = self.fetch_image_data_url(att).await {
                parts.push(ORContentPart::ImageUrl {
                    image_url: ORImageUrl { url: data_url },
                });
            }
        }
        Some(ORMessage {
            role: "user".into(),
            content: ORContent::Parts(parts),
        })
    }

    async fn fetch_image_data_url(&self, att: &Attachment) -> Option<String> {
        let url = format!(
            "{}/api/attachments/{}",
            self.server_url.trim_end_matches('/'),
            att.id
        );
        let resp = self
            .http
            .get(&url)
            .bearer_auth(&self.token)
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let bytes = resp.bytes().await.ok()?;
        if bytes.len() as u64 > MAX_IMAGE_BYTES {
            return None;
        }
        let mime = canonical_image_mime(&att.filename, &att.mime)?;
        Some(format!("data:{mime};base64,{}", encode_base64(&bytes)))
    }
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
    let mention = format!("@{}", bot_handle.to_ascii_lowercase());
    let mentioned = msg.body.to_ascii_lowercase().contains(&mention);
    let reply_to_bot = referenced.is_some_and(|m| m.author_id == bot_id);
    let keyword = trigger_re.is_match(&msg.body);
    mentioned || reply_to_bot || keyword
}

fn accepted_images(attachments: &[Attachment], limit: usize) -> Vec<&Attachment> {
    attachments
        .iter()
        .filter(|att| att.size <= MAX_IMAGE_BYTES && canonical_image_mime(&att.filename, &att.mime).is_some())
        .take(limit)
        .collect()
}

fn canonical_image_mime(filename: &str, mime: &str) -> Option<&'static str> {
    let base = mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    match base.as_str() {
        "image/png" => return Some("image/png"),
        "image/jpeg" => return Some("image/jpeg"),
        "image/webp" => return Some("image/webp"),
        "image/gif" => return Some("image/gif"),
        _ => {}
    }
    match filename
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => Some("image/png"),
        Some("jpg" | "jpeg") => Some("image/jpeg"),
        Some("webp") => Some("image/webp"),
        Some("gif") => Some("image/gif"),
        _ => None,
    }
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn format_answer(message: ORRespMessage) -> String {
    let mut answer = message.content.unwrap_or_default().trim().to_string();
    let mut sources: Vec<(String, String)> = Vec::new();
    for annotation in &message.annotations {
        let Some((url, title)) = annotation.citation() else {
            continue;
        };
        if sources.iter().any(|(existing, _)| existing == url) {
            continue;
        }
        let title = title.unwrap_or(url).replace(['[', ']'], "");
        sources.push((url.to_string(), title));
    }
    if !sources.is_empty() {
        if !answer.is_empty() {
            answer.push_str("\n\n");
        }
        answer.push_str("Sources:\n");
        for (index, (url, title)) in sources.into_iter().enumerate() {
            if index > 0 {
                answer.push('\n');
            }
            answer.push_str(&format!("[{}] [{}]({})", index + 1, title, url));
        }
    }
    answer
}

fn is_progress_only(value: &str) -> bool {
    let normalized = value
        .trim()
        .trim_matches(|character: char| !character.is_alphanumeric())
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "searching" | "searching the web" | "let me search" | "looking that up"
    )
}

fn truncate_for_error(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        truncated
    }
}

fn chunk_msg(value: &str, max_bytes: usize) -> Vec<String> {
    if value.len() <= max_bytes {
        return vec![value.to_string()];
    }
    let mut output = Vec::new();
    let mut current = String::new();
    for line in value.lines() {
        let sep = usize::from(!current.is_empty());
        if current.len() + sep + line.len() <= max_bytes {
            if !current.is_empty() {
                current.push('\n');
            }
            current.push_str(line);
            continue;
        }
        if !current.is_empty() {
            output.push(std::mem::take(&mut current));
        }
        if line.len() <= max_bytes {
            current.push_str(line);
            continue;
        }
        let mut rest = line;
        while rest.len() > max_bytes {
            let mut end = max_bytes;
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            output.push(rest[..end].to_string());
            rest = &rest[end..];
        }
        current.push_str(rest);
    }
    if !current.is_empty() {
        output.push(current);
    }
    output
}

fn ws_url_for(server_url: &str) -> String {
    let base = server_url.trim().trim_end_matches('/');
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else {
        format!("wss://{base}/ws")
    }
}

async fn resolve_token(
    http: &reqwest::Client,
    server_url: &str,
    invite: Option<&str>,
    handle: &str,
    token_file: &PathBuf,
) -> Result<String> {
    if let Ok(tok) = env::var("VIBENET_TOKEN") {
        if !tok.trim().is_empty() {
            return Ok(tok.trim().to_owned());
        }
    }
    if let Ok(existing) = fs::read_to_string(token_file) {
        let t = existing.trim();
        if !t.is_empty() {
            return Ok(t.to_owned());
        }
    }
    let Some(code) = invite else {
        bail!("provide --invite CODE / VIBENET_INVITE on first run, or VIBENET_TOKEN / existing --token-file");
    };
    let url = format!("{}/api/invites/redeem", server_url.trim_end_matches('/'));
    let resp = http
        .post(&url)
        .json(&RedeemInviteRequest {
            code: code.to_owned(),
            handle: Some(handle.to_owned()),
            device_label: "qwenbot".into(),
        })
        .send()
        .await
        .context("redeem invite request failed")?;
    if !resp.status().is_success() {
        bail!("redeem invite failed: {} {}", resp.status(), resp.text().await.unwrap_or_default());
    }
    let parsed: RedeemInviteResponse = resp.json().await.context("parse redeem response")?;
    fs::write(token_file, &parsed.access_token).context("save token file")?;
    println!("redeemed bot invite as @{} -> {}", parsed.member.handle, token_file.display());
    Ok(parsed.access_token)
}

async fn run_session(cfg: &BotConfig) -> Result<()> {
    let ws_url = ws_url_for(&cfg.server_url);
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .with_context(|| format!("connect {ws_url}"))?;
    let (mut sink, mut stream) = ws.split();

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ClientFrame>();
    out_tx.send(ClientFrame::Auth {
        token: cfg.token.clone(),
    })?;

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(json) = serde_json::to_string(&frame) {
                if sink.send(WsMessage::Text(json.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut bot_id = String::new();
    let mut bot_handle = String::from("qwen");
    let mut members: HashMap<String, Member> = HashMap::new();
    let mut histories: HashMap<StreamKey, Vec<Message>> = HashMap::new();

    while let Some(item) = stream.next().await {
        let Ok(WsMessage::Text(text)) = item else {
            continue;
        };
        let Ok(frame) = serde_json::from_str::<ServerFrame>(&text) else {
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
                    "vibenet-qwenbot online as @{bot_handle} (model: {}, {} channels)",
                    cfg.or_model,
                    channels.len()
                );
                for ch in channels {
                    if ch.kind == vibenet_proto::ChannelKind::Text {
                        let _ = out_tx.send(ClientFrame::Subscribe {
                            channel_id: ch.id,
                            thread_id: None,
                            before_seq: None,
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
                let key = StreamKey {
                    channel_id,
                    thread_id,
                };
                histories.insert(key, messages);
            }
            ServerFrame::MemberJoined { member } => {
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

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" => server_url = args.next().context("--server URL")?,
            "--invite" => invite = Some(args.next().context("--invite CODE")?),
            "--handle" => handle = args.next().context("--handle NAME")?,
            "--token-file" => token_file = PathBuf::from(args.next().context("--token-file PATH")?),
            "--help" | "-h" => {
                eprintln!("vibenet-qwenbot [--server URL] [--invite CODE] [--handle NAME] [--token-file PATH]");
                eprintln!("Requires OPENROUTER_KEY env var (optional OPENROUTER_MODEL).");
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

    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .build()
        .context("building HTTP client")?;

    let token = resolve_token(&http, &server_url, invite.as_deref(), &handle, &token_file).await?;
    let cfg = BotConfig {
        server_url,
        token,
        or_key,
        or_model,
        trigger_re: Regex::new(r"(?i)\bqwen\b")?,
        search_re: Regex::new(SEARCH_INTENT_PATTERN)?,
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
        let re = Regex::new(r"(?i)\bqwen\b").unwrap();
        let mut members = HashMap::new();
        members.insert(
            "u1".into(),
            Member {
                id: "u1".into(),
                handle: "alice".into(),
                kind: MemberKind::User,
                created_at: 0,
            },
        );
        members.insert(
            "b2".into(),
            Member {
                id: "b2".into(),
                handle: "other_bot".into(),
                kind: MemberKind::Bot,
                created_at: 0,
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
        };

        assert!(should_trigger(&mk("u1", "hey qwen what's up"), &members, "b1", "qwenbot", None, &re));
        assert!(should_trigger(&mk("u1", "ping @qwenbot"), &members, "b1", "qwenbot", None, &re));
        assert!(!should_trigger(&mk("u1", "hello everyone"), &members, "b1", "qwenbot", None, &re));
        assert!(should_trigger(&mk("u1", "follow up"), &members, "b1", "qwenbot", Some(&mk("b1", "hi")), &re));
        assert!(!should_trigger(&mk("b2", "hey qwen"), &members, "b1", "qwenbot", None, &re));
    }

    #[test]
    fn base64_and_search_and_citations_work() {
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        let search_re = Regex::new(SEARCH_INTENT_PATTERN).unwrap();
        assert!(search_re.is_match("what is the latest Rust release?"));
        assert!(!search_re.is_match("hi qwen"));
        assert!(is_progress_only("Searching..."));
        assert!(!is_progress_only("Searching found 3 links."));
        let formatted = format_answer(ORRespMessage {
            content: Some("Answer.".into()),
            annotations: vec![ORAnnotation {
                kind: "url_citation".into(),
                url: None,
                title: None,
                url_citation: Some(ORCitation {
                    url: "https://example.com".into(),
                    title: Some("Example".into()),
                }),
            }],
        });
        assert!(formatted.contains("[1] [Example](https://example.com)"));
    }
}
