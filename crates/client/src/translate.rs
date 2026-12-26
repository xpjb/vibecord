pub fn normalize_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/chat/completions")
    }
}

pub fn parse_custom_headers(raw: &str) -> Result<Vec<(String, String)>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    if trimmed.starts_with('{') {
        let value: serde_json::Value = serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid custom headers JSON: {e}"))?;
        let Some(map) = value.as_object() else {
            return Err("Custom headers JSON must be an object".into());
        };
        for (k, v) in map {
            let val = match v {
                serde_json::Value::String(s) => s.trim().to_owned(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => return Err(format!("Custom header \"{k}\" value must be a string")),
            };
            pairs.push((k.trim().to_owned(), val));
        }
    } else {
        for (idx, line) in trimmed.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else {
                return Err(format!(
                    "Custom header line {} must be 'Header: value' or JSON object",
                    idx + 1
                ));
            };
            pairs.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    for (name, value) in &pairs {
        if name.is_empty()
            || !name.bytes().all(|b| {
                (0x21..=0x7e).contains(&b)
                    && !matches!(
                        b,
                        b'(' | b')'
                            | b'<'
                            | b'>'
                            | b'@'
                            | b','
                            | b';'
                            | b':'
                            | b'\\'
                            | b'"'
                            | b'/'
                            | b'['
                            | b']'
                            | b'?'
                            | b'='
                            | b'{'
                            | b'}'
                    )
            })
        {
            return Err(format!("Invalid header name: {name}"));
        }
        if !value
            .bytes()
            .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
        {
            return Err(format!("Invalid value for header {name}"));
        }
    }
    Ok(pairs)
}

pub fn strip_think_blocks(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find("<think>") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start + 7..];
        let after_lower = after.to_ascii_lowercase();
        if let Some(end) = after_lower.find("</think>") {
            rest = &after[end + 8..];
        } else {
            break;
        }
    }
    out.trim().to_owned()
}

pub fn needs_translation(body: &str, target_lang: &str) -> bool {
    let mut cleaned = String::with_capacity(body.len());
    let mut in_fence = false;
    for line in body.lines() {
        let t = line.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let mut in_code = false;
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '`' {
                in_code = !in_code;
                cleaned.push(' ');
                continue;
            }
            if !in_code {
                cleaned.push(c);
            }
        }
        cleaned.push('\n');
    }

    let mut prose = String::with_capacity(cleaned.len());
    for tok in cleaned.split_whitespace() {
        let stripped = tok.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | ',' | '.' | ';' | '!'));
        if stripped.starts_with("http://")
            || stripped.starts_with("https://")
            || stripped.starts_with("www.")
        {
            continue;
        }
        if tok.starts_with('@') && tok.len() > 1 {
            continue;
        }
        if tok.len() > 2
            && tok.starts_with(':')
            && tok.ends_with(':')
            && tok[1..tok.len() - 1]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        if !prose.is_empty() {
            prose.push(' ');
        }
        prose.push_str(tok);
    }

    let mut han = 0usize;
    let mut latin = 0usize;
    let mut other_letter = 0usize;
    for c in prose.chars() {
        let cp = c as u32;
        if (0x3400..=0x4DBF).contains(&cp)
            || (0x4E00..=0x9FFF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0x20000..=0x2FA1F).contains(&cp)
        {
            han += 1;
        } else if c.is_ascii_alphabetic() || (0x00C0..=0x024F).contains(&cp) {
            latin += 1;
        } else if c.is_alphabetic() {
            other_letter += 1;
        }
    }

    if han + latin + other_letter == 0 {
        return false;
    }

    let tl = target_lang.trim().to_ascii_lowercase();
    let targets_chinese = tl.contains("chinese")
        || tl.starts_with("zh")
        || tl.contains("mandarin")
        || tl.contains("cantonese")
        || target_lang.contains('中')
        || target_lang.contains('汉')
        || target_lang.contains('漢')
        || target_lang.contains('简')
        || target_lang.contains('簡')
        || target_lang.contains('繁');

    if !targets_chinese {
        return true;
    }

    if other_letter > 0 {
        return true;
    }
    if han == 0 {
        return true;
    }
    if latin == 0 {
        return false;
    }

    let mut max_latin_run = 0usize;
    let mut cur_latin_run = 0usize;
    for tok in prose.split_whitespace() {
        let has_latin = tok.chars().any(|c| c.is_ascii_alphabetic());
        let has_han = tok.chars().any(|c| {
            let cp = c as u32;
            (0x3400..=0x4DBF).contains(&cp)
                || (0x4E00..=0x9FFF).contains(&cp)
                || (0xF900..=0xFAFF).contains(&cp)
                || (0x20000..=0x2FA1F).contains(&cp)
        });
        if has_latin && !has_han {
            cur_latin_run += 1;
            max_latin_run = max_latin_run.max(cur_latin_run);
        } else {
            cur_latin_run = 0;
        }
    }
    if max_latin_run >= 3 {
        return true;
    }
    han < 4
}

pub fn parse_batch_response(raw: &str, expected_ids: &[usize]) -> Vec<(usize, String)> {
    let cleaned = strip_think_blocks(raw);
    if cleaned.is_empty() || expected_ids.is_empty() {
        return Vec::new();
    }

    let mut results: Vec<(usize, String)> = Vec::new();
    let mut cursor = cleaned.as_str();
    while let Some(open) = cursor.find("<m ") {
        let after_open = &cursor[open + 3..];
        let Some(gt) = after_open.find('>') else {
            break;
        };
        let attrs = &after_open[..gt];
        let body_start = &after_open[gt + 1..];
        let Some(close) = body_start.find("</m>") else {
            break;
        };
        let inner = body_start[..close].trim();
        cursor = &body_start[close + 4..];

        if let Some(id_pos) = attrs.find("id=") {
            let val = attrs[id_pos + 3..].trim_start();
            let digits: String = val
                .trim_start_matches(['"', '\''])
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(id) = digits.parse::<usize>()
                && expected_ids.contains(&id)
                && !inner.is_empty()
                && !results.iter().any(|(seen, _)| *seen == id)
            {
                results.push((id, inner.to_owned()));
            }
        }
    }

    if results.is_empty() && expected_ids.len() == 1 {
        let trimmed = cleaned.trim();
        if !trimmed.is_empty() {
            results.push((expected_ids[0], trimmed.to_owned()));
        }
    }

    results
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::{
        needs_translation, normalize_completions_url, parse_batch_response, parse_custom_headers,
        strip_think_blocks,
    };
    use crate::storage::{TranslateConfig, translate_cache_path};
    use chad::Waker;
    use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
    use serde::{Deserialize, Serialize};
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};
    use tokio::sync::{Semaphore, mpsc as async_mpsc};

    const MAX_CACHE_ENTRIES: usize = 2_000;
    const MAX_BATCH_ITEMS: usize = 8;
    const MAX_BATCH_CHARS: usize = 2_000;
    const DEBOUNCE_MS: u64 = 220;
    const MAX_CONCURRENCY: usize = 2;
    const RETRY_COOLDOWN_SECS: u64 = 60;

    type CacheKey = (String, Option<i64>);

    #[derive(Serialize, Deserialize)]
    struct DiskCache {
        target_lang: String,
        entries: Vec<(String, Option<i64>, String)>,
    }

    enum WorkerReq {
        Queue {
            generation: u64,
            cfg: TranslateConfig,
            key: CacheKey,
            body: String,
        },
        Test {
            cfg: TranslateConfig,
        },
    }

    enum WorkerResult {
        BatchDone {
            generation: u64,
            translated: Vec<(CacheKey, String)>,
            failed_keys: Vec<CacheKey>,
            error: Option<String>,
        },
        TestDone(Result<String, String>),
    }

    async fn call_chat_completions(
        http: &reqwest::Client,
        cfg: &TranslateConfig,
        system: &str,
        user: &str,
    ) -> Result<String, String> {
        let url = normalize_completions_url(&cfg.base_url);
        if url.is_empty() {
            return Err("API Base URL is empty".into());
        }
        let model = cfg.model.trim();
        if model.is_empty() {
            return Err("Model slug is empty".into());
        }
        let custom_headers = parse_custom_headers(&cfg.custom_headers)?;
        let payload = serde_json::json!({
            "model": model,
            "temperature": 0.1,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ]
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|e| format!("Failed serializing request: {e}"))?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("http-referer"),
            HeaderValue::from_static("https://vibecord.local"),
        );
        headers.insert(
            HeaderName::from_static("x-title"),
            HeaderValue::from_static("Vibecord"),
        );
        let key = cfg.api_key.trim();
        if !key.is_empty() {
            let auth = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|_| "API key contains invalid header characters".to_owned())?;
            headers.insert(AUTHORIZATION, auth);
        }
        for (name, value) in custom_headers {
            let hn = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| format!("Invalid header name: {name}"))?;
            let hv = HeaderValue::from_str(&value)
                .map_err(|_| format!("Invalid value for header {name}"))?;
            headers.insert(hn, hv);
        }
        let resp = http
            .post(&url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|e| format!("Request failed: {e}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Failed reading response: {e}"))?;
        if !status.is_success() {
            let snippet = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.pointer("/error/message")
                        .and_then(|m| m.as_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| text.chars().take(160).collect());
            return Err(format!("HTTP {}: {}", status.as_u16(), snippet.trim()));
        }
        let json: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("Invalid JSON response: {e}"))?;
        let content = json
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Response missing choices[0].message.content".to_owned())?;
        Ok(content.to_owned())
    }

    pub struct Translator {
        waker: Waker,
        generation: u64,
        active_target_lang: String,
        active_endpoint_sig: (String, String, String, String),
        cache: HashMap<CacheKey, String>,
        cache_order: VecDeque<CacheKey>,
        in_flight: HashSet<CacheKey>,
        failed: HashMap<CacheKey, Instant>,
        last_error: Option<String>,
        test_status: Option<(bool, String)>,
        test_busy: bool,
        worker_tx: Option<async_mpsc::UnboundedSender<WorkerReq>>,
        result_rx: Option<mpsc::Receiver<WorkerResult>>,
    }

    impl Translator {
        pub fn new(waker: Waker, initial_cfg: &TranslateConfig) -> Self {
            let mut cache = HashMap::new();
            let mut cache_order = VecDeque::new();
            let target_norm = initial_cfg.target_lang.trim().to_ascii_lowercase();
            if let Ok(raw) = std::fs::read_to_string(translate_cache_path())
                && let Ok(disk) = serde_json::from_str::<DiskCache>(&raw)
                && disk.target_lang.trim().to_ascii_lowercase() == target_norm
            {
                for (id, edited_at, text) in disk.entries.into_iter().take(MAX_CACHE_ENTRIES) {
                    let key = (id, edited_at);
                    if !cache.contains_key(&key) {
                        cache_order.push_back(key.clone());
                        cache.insert(key, text);
                    }
                }
            }
            Self {
                waker,
                generation: 1,
                active_target_lang: target_norm,
                active_endpoint_sig: (
                    initial_cfg.base_url.trim().to_owned(),
                    initial_cfg.api_key.trim().to_owned(),
                    initial_cfg.model.trim().to_owned(),
                    initial_cfg.custom_headers.trim().to_owned(),
                ),
                cache,
                cache_order,
                in_flight: HashSet::new(),
                failed: HashMap::new(),
                last_error: None,
                test_status: None,
                test_busy: false,
                worker_tx: None,
                result_rx: None,
            }
        }

        fn ensure_worker(&mut self) -> &async_mpsc::UnboundedSender<WorkerReq> {
            if self.worker_tx.is_none() {
                let (req_tx, mut req_rx) = async_mpsc::unbounded_channel::<WorkerReq>();
                let (res_tx, res_rx) = mpsc::channel::<WorkerResult>();
                let waker = self.waker.clone();

                let _ = std::thread::Builder::new()
                    .name("vibecord-translate".into())
                    .spawn(move || {
                        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        else {
                            return;
                        };
                        rt.block_on(async move {
                            let http = reqwest::Client::builder()
                                .timeout(Duration::from_secs(30))
                                .build()
                                .unwrap_or_else(|_| reqwest::Client::new());
                            let sem = Arc::new(Semaphore::new(MAX_CONCURRENCY));
                            let mut queue: VecDeque<(u64, TranslateConfig, CacheKey, String)> =
                                VecDeque::new();
                            let mut flush_deadline: Option<tokio::time::Instant> = None;

                            loop {
                                let sleep_fut = async {
                                    if let Some(dl) = flush_deadline {
                                        tokio::time::sleep_until(dl).await;
                                    } else {
                                        std::future::pending::<()>().await;
                                    }
                                };

                                tokio::select! {
                                    maybe_req = req_rx.recv() => {
                                        let Some(req) = maybe_req else { break; };
                                        match req {
                                            WorkerReq::Queue { generation, cfg, key, body } => {
                                                queue.push_back((generation, cfg, key, body));
                                                if flush_deadline.is_none() {
                                                    flush_deadline = Some(
                                                        tokio::time::Instant::now()
                                                            + Duration::from_millis(DEBOUNCE_MS),
                                                    );
                                                }
                                                let queued_chars: usize =
                                                    queue.iter().map(|(_, _, _, b)| b.len()).sum();
                                                if queue.len() < MAX_BATCH_ITEMS
                                                    && queued_chars < MAX_BATCH_CHARS
                                                {
                                                    continue;
                                                }
                                            }
                                            WorkerReq::Test { cfg } => {
                                                let http_c = http.clone();
                                                let res_tx_c = res_tx.clone();
                                                let waker_c = waker.clone();
                                                tokio::spawn(async move {
                                                    let target = if cfg.target_lang.trim().is_empty() {
                                                        "Simplified Chinese"
                                                    } else {
                                                        cfg.target_lang.trim()
                                                    };
                                                    let sys = format!(
                                                        "You are a chat translation engine. Translate into natural {target}. Return ONLY the translation with no explanations."
                                                    );
                                                    let out = call_chat_completions(
                                                        &http_c,
                                                        &cfg,
                                                        &sys,
                                                        "Hello! Testing inline translation.",
                                                    )
                                                    .await
                                                    .map(|s| strip_think_blocks(&s));
                                                    let _ = res_tx_c.send(WorkerResult::TestDone(out));
                                                    waker_c.wake();
                                                });
                                                continue;
                                            }
                                        }
                                    }
                                    _ = sleep_fut => {}
                                }

                                flush_deadline = None;
                                while !queue.is_empty() {
                                    let Some((batch_gen, cfg, first_key, first_body)) = queue.pop_front() else {
                                        break;
                                    };
                                    let mut batch_chars = first_body.len();
                                    let mut batch = vec![(first_key, first_body)];
                                    while batch.len() < MAX_BATCH_ITEMS {
                                        let Some((next_gen, _, _, next_body)) = queue.front() else {
                                            break;
                                        };
                                        if *next_gen != batch_gen
                                            || batch_chars + next_body.len() > MAX_BATCH_CHARS
                                        {
                                            break;
                                        }
                                        let (_, _, k, b) = queue.pop_front().unwrap();
                                        batch_chars += b.len();
                                        batch.push((k, b));
                                    }

                                    let http_c = http.clone();
                                    let sem_c = sem.clone();
                                    let res_tx_c = res_tx.clone();
                                    let waker_c = waker.clone();
                                    tokio::spawn(async move {
                                        let Ok(_permit) = sem_c.acquire_owned().await else {
                                            return;
                                        };
                                        let target = if cfg.target_lang.trim().is_empty() {
                                            "Simplified Chinese"
                                        } else {
                                            cfg.target_lang.trim()
                                        };
                                        let sys = format!(
                                            "You are a chat translation engine. Translate each <m id=\"...\"> message into natural, colloquial {target} matching casual chat tone. Translate every sentence, clause, and phrase in full; no part of the source prose may stay untranslated. Keep code, URLs, @mentions, and proper nouns without an established {target} form inline. Output ONLY the translated <m id=\"...\">...</m> blocks in the same order. NO explanations. NO notes."
                                        );
                                        let mut user_payload = String::new();
                                        let mut expected_ids = Vec::with_capacity(batch.len());
                                        for (idx, (_, body)) in batch.iter().enumerate() {
                                            let num = idx + 1;
                                            expected_ids.push(num);
                                            if !user_payload.is_empty() {
                                                user_payload.push('\n');
                                            }
                                            user_payload.push_str(&format!(
                                                "<m id=\"{num}\">{body}</m>"
                                            ));
                                        }

                                        let mut translated: Vec<(CacheKey, String)> = Vec::new();
                                        let mut failed_keys: Vec<CacheKey> = Vec::new();
                                        let mut last_err: Option<String> = None;

                                        match call_chat_completions(&http_c, &cfg, &sys, &user_payload)
                                            .await
                                        {
                                            Ok(raw) => {
                                                let parsed =
                                                    parse_batch_response(&raw, &expected_ids);
                                                let mut found: HashMap<usize, String> =
                                                    parsed.into_iter().collect();
                                                for (idx, (key, body)) in batch.into_iter().enumerate()
                                                {
                                                    let num = idx + 1;
                                                    if let Some(tr) = found.remove(&num) {
                                                        translated.push((key, tr));
                                                    } else {
                                                        let single_sys = format!(
                                                            "You are a chat translation engine. Translate the following chat message into natural, colloquial {target}. Translate every sentence and phrase in full. Keep code, URLs, and @mentions inline. Return ONLY the translation. NO explanations. NO notes."
                                                        );
                                                        match call_chat_completions(
                                                            &http_c,
                                                            &cfg,
                                                            &single_sys,
                                                            &body,
                                                        )
                                                        .await
                                                        {
                                                            Ok(single_raw) => {
                                                                let cleaned =
                                                                    strip_think_blocks(&single_raw);
                                                                if cleaned.is_empty() {
                                                                    failed_keys.push(key);
                                                                } else {
                                                                    translated.push((key, cleaned));
                                                                }
                                                            }
                                                            Err(err) => {
                                                                last_err = Some(err);
                                                                failed_keys.push(key);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Err(err) => {
                                                last_err = Some(err);
                                                for (key, _) in batch {
                                                    failed_keys.push(key);
                                                }
                                            }
                                        }

                                        let _ = res_tx_c.send(WorkerResult::BatchDone {
                                            generation: batch_gen,
                                            translated,
                                            failed_keys,
                                            error: last_err,
                                        });
                                        waker_c.wake();
                                    });
                                }
                            }
                        });
                    });

                self.worker_tx = Some(req_tx);
                self.result_rx = Some(res_rx);
            }
            self.worker_tx.as_ref().unwrap()
        }

        pub fn configure(&mut self, cfg: &TranslateConfig) {
            let next_target = cfg.target_lang.trim().to_ascii_lowercase();
            let next_sig = (
                cfg.base_url.trim().to_owned(),
                cfg.api_key.trim().to_owned(),
                cfg.model.trim().to_owned(),
                cfg.custom_headers.trim().to_owned(),
            );
            if next_target != self.active_target_lang {
                self.active_target_lang = next_target;
                self.generation = self.generation.wrapping_add(1);
                self.cache.clear();
                self.cache_order.clear();
                self.in_flight.clear();
                self.failed.clear();
                self.last_error = None;
            }
            if next_sig != self.active_endpoint_sig {
                self.active_endpoint_sig = next_sig;
                self.failed.clear();
                self.last_error = None;
            }
        }

        pub fn get(&self, msg_id: &str, edited_at: Option<i64>) -> Option<&str> {
            self.cache
                .get(&(msg_id.to_owned(), edited_at))
                .map(String::as_str)
        }

        pub fn observe_visible(
            &mut self,
            msg_id: &str,
            edited_at: Option<i64>,
            body: &str,
            cfg: &TranslateConfig,
        ) {
            if !cfg.enabled || !cfg.is_configured() {
                return;
            }
            if !needs_translation(body, &cfg.target_lang) {
                return;
            }
            let key = (msg_id.to_owned(), edited_at);
            if self.cache.contains_key(&key) || self.in_flight.contains(&key) {
                return;
            }
            if let Some(at) = self.failed.get(&key)
                && at.elapsed() < Duration::from_secs(RETRY_COOLDOWN_SECS)
            {
                return;
            }
            self.failed.remove(&key);
            self.in_flight.insert(key.clone());
            let generation = self.generation;
            let cfg_clone = cfg.clone();
            let body_owned = body.to_owned();
            let _ = self.ensure_worker().send(WorkerReq::Queue {
                generation,
                cfg: cfg_clone,
                key,
                body: body_owned,
            });
        }

        pub fn poll(&mut self) -> bool {
            let mut changed = false;
            let mut cache_dirty = false;
            let mut drained = Vec::new();
            if let Some(rx) = &self.result_rx {
                while let Ok(item) = rx.try_recv() {
                    drained.push(item);
                }
            }
            for item in drained {
                match item {
                    WorkerResult::BatchDone {
                        generation,
                        translated,
                        failed_keys,
                        error,
                    } => {
                        if generation != self.generation {
                            continue;
                        }
                        let had_ok = !translated.is_empty();
                        for (key, text) in translated {
                            self.in_flight.remove(&key);
                            self.failed.remove(&key);
                            if !self.cache.contains_key(&key) {
                                self.cache_order.push_back(key.clone());
                            }
                            self.cache.insert(key, text);
                            while self.cache_order.len() > MAX_CACHE_ENTRIES {
                                if let Some(old) = self.cache_order.pop_front() {
                                    self.cache.remove(&old);
                                }
                            }
                            changed = true;
                            cache_dirty = true;
                        }
                        let now = Instant::now();
                        for key in failed_keys {
                            self.in_flight.remove(&key);
                            self.failed.insert(key, now);
                        }
                        if let Some(err) = error {
                            self.last_error = Some(err);
                            changed = true;
                        } else if had_ok {
                            self.last_error = None;
                        }
                    }
                    WorkerResult::TestDone(res) => {
                        self.test_busy = false;
                        self.test_status = Some(match res {
                            Ok(tr) => (true, format!("OK: {tr}")),
                            Err(err) => (false, err),
                        });
                        changed = true;
                    }
                }
            }
            if cache_dirty {
                let entries: Vec<(String, Option<i64>, String)> = self
                    .cache_order
                    .iter()
                    .filter_map(|k| {
                        self.cache
                            .get(k)
                            .map(|v| (k.0.clone(), k.1, v.clone()))
                    })
                    .collect();
                let disk = DiskCache {
                    target_lang: self.active_target_lang.clone(),
                    entries,
                };
                let path = translate_cache_path();
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Ok(json) = serde_json::to_string(&disk) {
                    let _ = std::fs::write(path, json);
                }
            }
            changed
        }

        pub fn test_config(&mut self, cfg: TranslateConfig) {
            self.test_busy = true;
            self.test_status = Some((true, "Testing...".into()));
            let _ = self.ensure_worker().send(WorkerReq::Test { cfg });
        }

        pub fn clear_cache(&mut self) {
            self.generation = self.generation.wrapping_add(1);
            self.cache.clear();
            self.cache_order.clear();
            self.in_flight.clear();
            self.failed.clear();
            self.last_error = None;
            let _ = std::fs::remove_file(translate_cache_path());
        }

        pub fn last_error(&self) -> Option<&str> {
            self.last_error.as_deref()
        }

        pub fn test_status(&self) -> Option<(bool, &str)> {
            self.test_status.as_ref().map(|(ok, s)| (*ok, s.as_str()))
        }

        pub fn test_busy(&self) -> bool {
            self.test_busy
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use crate::storage::TranslateConfig;
    use chad::Waker;

    pub struct Translator;

    impl Translator {
        pub fn new(_waker: Waker, _initial_cfg: &TranslateConfig) -> Self {
            Self
        }

        pub fn configure(&mut self, _cfg: &TranslateConfig) {}

        pub fn get(&self, _msg_id: &str, _edited_at: Option<i64>) -> Option<&str> {
            None
        }

        pub fn observe_visible(
            &mut self,
            _msg_id: &str,
            _edited_at: Option<i64>,
            _body: &str,
            _cfg: &TranslateConfig,
        ) {
        }

        pub fn poll(&mut self) -> bool {
            false
        }

        pub fn test_config(&mut self, _cfg: TranslateConfig) {}

        pub fn clear_cache(&mut self) {}

        pub fn last_error(&self) -> Option<&str> {
            None
        }

        pub fn test_status(&self) -> Option<(bool, &str)> {
            None
        }

        pub fn test_busy(&self) -> bool {
            false
        }
    }
}

pub use imp::Translator;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_normalization_handles_base_and_full_paths() {
        assert_eq!(
            normalize_completions_url("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api/v1/chat/completions"
        );
        assert_eq!(
            normalize_completions_url("https://opencode.ai/zen/v1/"),
            "https://opencode.ai/zen/v1/chat/completions"
        );
        assert_eq!(
            normalize_completions_url("http://localhost:11434/v1/chat/completions"),
            "http://localhost:11434/v1/chat/completions"
        );
        assert_eq!(normalize_completions_url("   "), "");
    }

    #[test]
    fn strip_think_removes_reasoning_blocks() {
        assert_eq!(
            strip_think_blocks("<think>let me translate</think>\n<m id=\"1\">你好</m>"),
            "<m id=\"1\">你好</m>"
        );
        assert_eq!(
            strip_think_blocks("<THINK>nested</THINK>hello"),
            "hello"
        );
        assert_eq!(strip_think_blocks("plain text"), "plain text");
    }

    #[test]
    fn needs_translation_skips_noise_and_chinese() {
        assert!(!needs_translation("", "Simplified Chinese"));
        assert!(!needs_translation("   😂🔥👍  ", "Simplified Chinese"));
        assert!(!needs_translation("12345 67890!", "Simplified Chinese"));
        assert!(!needs_translation("https://example.com/foo?bar=1", "Simplified Chinese"));
        assert!(!needs_translation("```rust\nfn main() {}\n```", "Simplified Chinese"));
        assert!(!needs_translation("@alice :pepe_happy:", "Simplified Chinese"));
        assert!(!needs_translation("哈哈好的没问题", "Simplified Chinese"));
        assert!(!needs_translation("我用 openrouter 跑 qwen 的", "Simplified Chinese"));
        assert!(needs_translation("nah bro that's cooked", "Simplified Chinese"));
        assert!(needs_translation("why did you say 中文 here", "Simplified Chinese"));
        assert!(needs_translation("これは日本語です", "Simplified Chinese"));
        assert!(needs_translation("한국어 테스트", "Simplified Chinese"));
        assert!(needs_translation("哈哈好的", "English"));
    }

    #[test]
    fn parse_batch_extracts_tags_and_falls_back_for_single() {
        let raw = "<think>ok</think>\n<m id=\"1\">兄弟这也太离谱了</m>\n<m id=\"2\">你把修复推上去了吗</m>";
        assert_eq!(
            parse_batch_response(raw, &[1, 2]),
            vec![
                (1, "兄弟这也太离谱了".to_owned()),
                (2, "你把修复推上去了吗".to_owned()),
            ]
        );
        assert_eq!(
            parse_batch_response("你好世界", &[1]),
            vec![(1, "你好世界".to_owned())]
        );
        assert!(parse_batch_response("untagged multi", &[1, 2]).is_empty());
    }

    #[test]
    fn parse_custom_headers_supports_json_and_lines() {
        assert_eq!(parse_custom_headers("  \n  ").unwrap(), vec![]);
        assert_eq!(
            parse_custom_headers(r#"{"X-Custom": "abc", "X-Num": 42}"#).unwrap(),
            vec![
                ("X-Custom".to_owned(), "abc".to_owned()),
                ("X-Num".to_owned(), "42".to_owned()),
            ]
        );
        assert_eq!(
            parse_custom_headers("User-Agent: Test/1.0 (Linux; x64)\n\nX-Api-Key: secret:123")
                .unwrap(),
            vec![
                ("User-Agent".to_owned(), "Test/1.0 (Linux; x64)".to_owned()),
                ("X-Api-Key".to_owned(), "secret:123".to_owned()),
            ]
        );
        assert!(parse_custom_headers("{not json").is_err());
        assert!(parse_custom_headers("missing-colon").is_err());
        assert!(parse_custom_headers("Bad Name: ok").is_err());
        assert!(parse_custom_headers(r#"{"X-Null": null}"#).is_err());
    }
}
