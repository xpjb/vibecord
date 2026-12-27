use vibecord_proto::{
    Attachment, ClientFrame, InspectInviteResponse, PairDeviceResponse, RedeemInviteResponse,
    ServerFrame,
};

#[derive(Debug)]
pub enum NetCommand {
    InspectInvite {
        server_url: String,
        code: String,
    },
    RedeemInvite {
        server_url: String,
        code: String,
        handle: Option<String>,
        passphrase: Option<String>,
        device_label: String,
    },
    Login {
        server_url: String,
        handle: String,
        passphrase: String,
        device_label: String,
    },
    SetPassphrase {
        server_url: String,
        token: String,
        current_passphrase: Option<String>,
        new_passphrase: String,
        revoke_other_devices: bool,
    },
    Connect {
        server_url: String,
        token: String,
    },
    ReconnectNow,
    Disconnect,
    Send(ClientFrame),
    PairDevice {
        server_url: String,
        token: String,
        label: String,
    },
    UploadAttachment {
        server_url: String,
        token: String,
        filename: String,
        mime: String,
        bytes: Vec<u8>,
    },
    DownloadAttachment {
        server_url: String,
        token: String,
        attachment_id: String,
    },
    SubmitFeedback {
        server_url: String,
        token: Option<String>,
        body: String,
        context: String,
        attachment_ids: Vec<String>,
    },
}

#[derive(Debug)]
pub enum NetEvent {
    InviteInspected {
        server_url: String,
        code: String,
        info: InspectInviteResponse,
    },
    InviteInspectFailed {
        server_url: String,
        message: String,
    },
    Redeemed {
        server_url: String,
        response: RedeemInviteResponse,
    },
    Connected,
    PingRtt(u32),
    Reconnecting {
        attempt: u32,
        wait_secs: u32,
    },
    Disconnected(String),
    Frame(ServerFrame),
    Paired(PairDeviceResponse),
    AttachmentUploaded(Attachment),
    AttachmentDownloaded {
        id: String,
        bytes: Vec<u8>,
    },
    FeedbackSent,
    PassphraseUpdated,
    PassphraseFailed(String),
    Error(String),
}

fn backoff_secs(attempt: u32) -> u32 {
    match attempt {
        0 | 1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        _ => 15,
    }
}

pub fn ws_url_for(server_url: &str) -> String {
    let base = server_url.trim().trim_end_matches('/');
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/ws")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/ws")
    } else if base.starts_with("wss://") || base.starts_with("ws://") {
        format!("{base}/ws")
    } else {
        format!("https://{base}/ws")
    }
}

pub fn http_url_for(server_url: &str, path: &str) -> String {
    let base = server_url.trim().trim_end_matches('/');
    if base.starts_with("http://") || base.starts_with("https://") {
        format!("{base}{path}")
    } else {
        format!("https://{base}{path}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::{NetCommand, NetEvent, http_url_for, ws_url_for};
    use chad::Waker;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::mpsc;
    use tokio::sync::mpsc as async_mpsc;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use vibecord_proto::{
        ClientFrame, ErrorResponse, FeedbackEntry, InspectInviteRequest, InspectInviteResponse,
        LoginRequest, PairDeviceRequest, PairDeviceResponse, RedeemInviteRequest,
        RedeemInviteResponse, ServerFrame, SetPassphraseRequest, SubmitFeedbackRequest,
        UploadAttachmentResponse,
    };

    pub struct NetClient {
        cmd_tx: async_mpsc::UnboundedSender<NetCommand>,
        ev_rx: mpsc::Receiver<NetEvent>,
    }

    impl NetClient {
        pub fn new(waker: Waker) -> Self {
            #[cfg(not(target_os = "android"))]
            let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
            let (cmd_tx, mut cmd_rx) = async_mpsc::unbounded_channel::<NetCommand>();
            let (ev_tx, ev_rx) = mpsc::channel::<NetEvent>();

            std::thread::Builder::new()
                .name("vibecord-net".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("build tokio runtime");
                    rt.block_on(async move {
                        let http = reqwest::Client::new();
                        let ws_tx_shared: std::sync::Arc<
                            std::sync::Mutex<Option<async_mpsc::UnboundedSender<ClientFrame>>>,
                        > = std::sync::Arc::new(std::sync::Mutex::new(None));
                        let mut ws_task: Option<tokio::task::JoinHandle<()>> = None;
                        let mut current_target: Option<(String, String)> = None;

                        let spawn_connect = |server_url: String,
                                             token: String,
                                             ws_tx_shared: std::sync::Arc<
                                                 std::sync::Mutex<
                                                     Option<async_mpsc::UnboundedSender<ClientFrame>>,
                                                 >,
                                             >,
                                             ev_tx_c: mpsc::Sender<NetEvent>,
                                             waker_c: Waker| {
                            tokio::spawn(async move {
                                let url = ws_url_for(&server_url);
                                let mut attempt = 0u32;
                                loop {
                                    let connect_res = tokio::time::timeout(
                                        std::time::Duration::from_secs(12),
                                        tokio_tungstenite::connect_async(&url),
                                    )
                                    .await;
                                    let ws = match connect_res {
                                        Ok(Ok((ws, _))) => Some(ws),
                                        Ok(Err(err)) => {
                                            let _ = ev_tx_c.send(NetEvent::Disconnected(format!(
                                                "connect failed: {err}"
                                            )));
                                            waker_c.wake();
                                            None
                                        }
                                        Err(_) => {
                                            let _ = ev_tx_c.send(NetEvent::Disconnected(
                                                "connect timed out".into(),
                                            ));
                                            waker_c.wake();
                                            None
                                        }
                                    };
                                    if let Some(ws) = ws {
                                        let (mut sink, mut stream) = ws.split();
                                        let auth_json = serde_json::to_string(&ClientFrame::Auth {
                                            token: token.clone(),
                                        })
                                        .unwrap();
                                        if sink
                                            .send(WsMessage::Text(auth_json.into()))
                                            .await
                                            .is_ok()
                                        {
                                            attempt = 0;
                                            let (out_tx, mut out_rx) =
                                                async_mpsc::unbounded_channel::<ClientFrame>();
                                            *ws_tx_shared.lock().unwrap() = Some(out_tx.clone());
                                            let _ = ev_tx_c.send(NetEvent::Connected);
                                            waker_c.wake();

                                            let writer = tokio::spawn(async move {
                                                while let Some(frame) = out_rx.recv().await {
                                                    let Ok(json) = serde_json::to_string(&frame) else {
                                                        continue;
                                                    };
                                                    if sink
                                                        .send(WsMessage::Text(json.into()))
                                                        .await
                                                        .is_err()
                                                    {
                                                        break;
                                                    }
                                                }
                                            });

                                            let mut heartbeat = tokio::time::interval(
                                                std::time::Duration::from_secs(15),
                                            );
                                            heartbeat.tick().await;
                                            let mut missed_pongs = 0u8;
                                            let mut ping_sent: Option<std::time::Instant> = None;
                                            let mut reason = "connection closed".to_owned();

                                            loop {
                                                tokio::select! {
                                                    _ = heartbeat.tick() => {
                                                        if missed_pongs >= 2 {
                                                            reason = "connection timed out".into();
                                                            break;
                                                        }
                                                        missed_pongs = missed_pongs.saturating_add(1);
                                                        ping_sent = Some(std::time::Instant::now());
                                                        if out_tx.send(ClientFrame::Ping).is_err() {
                                                            break;
                                                        }
                                                    }
                                                    msg = stream.next() => {
                                                        let Some(msg) = msg else { break; };
                                                        missed_pongs = 0;
                                                        match msg {
                                                            Ok(WsMessage::Text(text)) => {
                                                                if let Ok(frame) =
                                                                    serde_json::from_str::<ServerFrame>(&text)
                                                                {
                                                                    if matches!(frame, ServerFrame::Pong)
                                                                        && let Some(t0) = ping_sent.take()
                                                                    {
                                                                        let ms = t0.elapsed().as_millis().min(9999) as u32;
                                                                        let _ = ev_tx_c.send(NetEvent::PingRtt(ms));
                                                                    }
                                                                    let _ = ev_tx_c.send(NetEvent::Frame(frame));
                                                                    waker_c.wake();
                                                                }
                                                            }
                                                            Ok(WsMessage::Close(_)) | Err(_) => break,
                                                            _ => {}
                                                        }
                                                    }
                                                }
                                            }
                                            *ws_tx_shared.lock().unwrap() = None;
                                            writer.abort();
                                            let _ = ev_tx_c.send(NetEvent::Disconnected(reason));
                                            waker_c.wake();
                                        } else {
                                            let _ = ev_tx_c.send(NetEvent::Disconnected(
                                                "failed to send auth".into(),
                                            ));
                                            waker_c.wake();
                                        }
                                    }

                                    attempt = attempt.saturating_add(1);
                                    let wait_secs = super::backoff_secs(attempt);
                                    let _ = ev_tx_c.send(NetEvent::Reconnecting {
                                        attempt,
                                        wait_secs,
                                    });
                                    waker_c.wake();
                                    tokio::time::sleep(std::time::Duration::from_secs(
                                        u64::from(wait_secs),
                                    ))
                                    .await;
                                }
                            })
                        };

                        while let Some(cmd) = cmd_rx.recv().await {
                            match cmd {
                                NetCommand::Disconnect => {
                                    current_target = None;
                                    *ws_tx_shared.lock().unwrap() = None;
                                    if let Some(handle) = ws_task.take() {
                                        handle.abort();
                                    }
                                }
                                NetCommand::Send(frame) => {
                                    if let Some(tx) = ws_tx_shared.lock().unwrap().as_ref() {
                                        let _ = tx.send(frame);
                                    }
                                }
                                NetCommand::Connect { server_url, token } => {
                                    current_target = Some((server_url.clone(), token.clone()));
                                    *ws_tx_shared.lock().unwrap() = None;
                                    if let Some(handle) = ws_task.take() {
                                        handle.abort();
                                    }
                                    ws_task = Some(spawn_connect(
                                        server_url,
                                        token,
                                        ws_tx_shared.clone(),
                                        ev_tx.clone(),
                                        waker.clone(),
                                    ));
                                }
                                NetCommand::ReconnectNow => {
                                    if let Some((server_url, token)) = current_target.clone() {
                                        *ws_tx_shared.lock().unwrap() = None;
                                        if let Some(handle) = ws_task.take() {
                                            handle.abort();
                                        }
                                        ws_task = Some(spawn_connect(
                                            server_url,
                                            token,
                                            ws_tx_shared.clone(),
                                            ev_tx.clone(),
                                            waker.clone(),
                                        ));
                                    }
                                }
                                NetCommand::InspectInvite { server_url, code } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/invites/inspect");
                                        let res = http
                                            .post(&url)
                                            .json(&InspectInviteRequest { code: code.clone() })
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                match resp.json::<InspectInviteResponse>().await {
                                                    Ok(info) => {
                                                        let _ = ev_tx.send(
                                                            NetEvent::InviteInspected {
                                                                server_url,
                                                                code,
                                                                info,
                                                            },
                                                        );
                                                    }
                                                    Err(err) => {
                                                        let _ = ev_tx.send(
                                                            NetEvent::InviteInspectFailed {
                                                                server_url,
                                                                message: err.to_string(),
                                                            },
                                                        );
                                                    }
                                                }
                                            }
                                            Ok(resp) => {
                                                let message = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "invite rejected".into());
                                                let _ = ev_tx.send(NetEvent::InviteInspectFailed {
                                                    server_url,
                                                    message,
                                                });
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::InviteInspectFailed {
                                                    server_url,
                                                    message: err.to_string(),
                                                });
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::RedeemInvite {
                                    server_url,
                                    code,
                                    handle,
                                    passphrase,
                                    device_label,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/invites/redeem");
                                        let res = http
                                            .post(&url)
                                            .json(&RedeemInviteRequest {
                                                code,
                                                handle,
                                                passphrase,
                                                device_label,
                                            })
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                match resp.json::<RedeemInviteResponse>().await {
                                                    Ok(parsed) => {
                                                        let _ = ev_tx.send(NetEvent::Redeemed {
                                                            server_url,
                                                            response: parsed,
                                                        });
                                                    }
                                                    Err(err) => {
                                                        let _ = ev_tx.send(NetEvent::Error(
                                                            err.to_string(),
                                                        ));
                                                    }
                                                }
                                            }
                                            Ok(resp) => {
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "invite rejected".into());
                                                let _ = ev_tx.send(NetEvent::Error(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::Error(err.to_string()));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::Login {
                                    server_url,
                                    handle,
                                    passphrase,
                                    device_label,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/auth/login");
                                        let res = http
                                            .post(&url)
                                            .json(&LoginRequest {
                                                handle,
                                                passphrase,
                                                device_label,
                                            })
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                match resp.json::<RedeemInviteResponse>().await {
                                                    Ok(parsed) => {
                                                        let _ = ev_tx.send(NetEvent::Redeemed {
                                                            server_url,
                                                            response: parsed,
                                                        });
                                                    }
                                                    Err(err) => {
                                                        let _ = ev_tx.send(NetEvent::Error(
                                                            err.to_string(),
                                                        ));
                                                    }
                                                }
                                            }
                                            Ok(resp) => {
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "sign in failed".into());
                                                let _ = ev_tx.send(NetEvent::Error(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::Error(err.to_string()));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::SetPassphrase {
                                    server_url,
                                    token,
                                    current_passphrase,
                                    new_passphrase,
                                    revoke_other_devices,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/auth/passphrase");
                                        let res = http
                                            .post(&url)
                                            .bearer_auth(&token)
                                            .json(&SetPassphraseRequest {
                                                current_passphrase,
                                                new_passphrase,
                                                revoke_other_devices,
                                            })
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                let _ = ev_tx.send(NetEvent::PassphraseUpdated);
                                            }
                                            Ok(resp) => {
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| {
                                                        "failed updating passphrase".into()
                                                    });
                                                let _ = ev_tx.send(NetEvent::PassphraseFailed(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::PassphraseFailed(
                                                    err.to_string(),
                                                ));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::PairDevice {
                                    server_url,
                                    token,
                                    label,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/devices/pair");
                                        let res = http
                                            .post(&url)
                                            .bearer_auth(&token)
                                            .json(&PairDeviceRequest { label })
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                if let Ok(parsed) =
                                                    resp.json::<PairDeviceResponse>().await
                                                {
                                                    let _ = ev_tx.send(NetEvent::Paired(parsed));
                                                }
                                            }
                                            Ok(resp) => {
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "pair failed".into());
                                                let _ = ev_tx.send(NetEvent::Error(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::Error(err.to_string()));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::UploadAttachment {
                                    server_url,
                                    token,
                                    filename,
                                    mime,
                                    bytes,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/attachments");
                                        let part = reqwest::multipart::Part::bytes(bytes)
                                            .file_name(filename)
                                            .mime_str(&mime)
                                            .unwrap_or_else(|_| {
                                                reqwest::multipart::Part::bytes(Vec::new())
                                            });
                                        let form =
                                            reqwest::multipart::Form::new().part("file", part);
                                        let res = http
                                            .post(&url)
                                            .bearer_auth(&token)
                                            .multipart(form)
                                            .send()
                                            .await;
                                        match res {
                                            Ok(resp) if resp.status().is_success() => {
                                                if let Ok(parsed) =
                                                    resp.json::<UploadAttachmentResponse>().await
                                                {
                                                    let _ = ev_tx.send(
                                                        NetEvent::AttachmentUploaded(
                                                            parsed.attachment,
                                                        ),
                                                    );
                                                }
                                            }
                                            Ok(resp) => {
                                                let status = resp.status();
                                                let msg = if status
                                                    == reqwest::StatusCode::PAYLOAD_TOO_LARGE
                                                {
                                                    format!(
                                                        "File too large — max upload size is {} MiB",
                                                        vibecord_proto::MAX_ATTACHMENT_BYTES
                                                            / (1024 * 1024)
                                                    )
                                                } else {
                                                    resp.json::<ErrorResponse>()
                                                        .await
                                                        .map(|e| e.message)
                                                        .unwrap_or_else(|_| {
                                                            format!("Upload failed (HTTP {})", status.as_u16())
                                                        })
                                                };
                                                let _ = ev_tx.send(NetEvent::Error(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::Error(err.to_string()));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                                NetCommand::DownloadAttachment {
                                    server_url,
                                    token,
                                    attachment_id,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(
                                            &server_url,
                                            &format!("/api/attachments/{attachment_id}"),
                                        );
                                        if let Ok(resp) =
                                            http.get(&url).bearer_auth(&token).send().await
                                        {
                                            if resp.status().is_success() {
                                                if let Ok(bytes) = resp.bytes().await {
                                                    let _ = ev_tx.send(
                                                        NetEvent::AttachmentDownloaded {
                                                            id: attachment_id,
                                                            bytes: bytes.to_vec(),
                                                        },
                                                    );
                                                    waker.wake();
                                                }
                                            }
                                        }
                                    });
                                }
                                NetCommand::SubmitFeedback {
                                    server_url,
                                    token,
                                    body,
                                    context,
                                    attachment_ids,
                                } => {
                                    let http = http.clone();
                                    let ev_tx = ev_tx.clone();
                                    let waker = waker.clone();
                                    tokio::spawn(async move {
                                        let url = http_url_for(&server_url, "/api/feedback");
                                        let mut req = http.post(&url).json(&SubmitFeedbackRequest {
                                            body,
                                            context: Some(context),
                                            attachment_ids,
                                        });
                                        if let Some(tok) = token {
                                            req = req.bearer_auth(tok);
                                        }
                                        match req.send().await {
                                            Ok(resp) if resp.status().is_success() => {
                                                let _ = resp.json::<FeedbackEntry>().await;
                                                let _ = ev_tx.send(NetEvent::FeedbackSent);
                                            }
                                            Ok(resp) => {
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "feedback failed".into());
                                                let _ = ev_tx.send(NetEvent::Error(msg));
                                            }
                                            Err(err) => {
                                                let _ = ev_tx.send(NetEvent::Error(err.to_string()));
                                            }
                                        }
                                        waker.wake();
                                    });
                                }
                            }
                        }
                    });
                })
                .expect("spawn net thread");

            Self { cmd_tx, ev_rx }
        }

        pub fn send(&mut self, cmd: NetCommand) {
            let _ = self.cmd_tx.send(cmd);
        }

        pub fn drain_events(&mut self) -> Vec<NetEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.ev_rx.try_recv() {
                out.push(ev);
            }
            out
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{NetCommand, NetEvent, http_url_for, ws_url_for};
    use chad::Waker;
    use std::{cell::RefCell, rc::Rc};
    use vibecord_proto::{
        ClientFrame, ErrorResponse, FeedbackEntry, InspectInviteRequest, InspectInviteResponse,
        LoginRequest, PairDeviceRequest, PairDeviceResponse, RedeemInviteRequest,
        RedeemInviteResponse, ServerFrame, SetPassphraseRequest, SubmitFeedbackRequest,
        UploadAttachmentResponse,
    };
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use wasm_bindgen_futures::JsFuture;

    struct WsState {
        waker: Waker,
        events: Rc<RefCell<Vec<NetEvent>>>,
        target: Option<(String, String)>,
        socket: Option<web_sys::WebSocket>,
        epoch: u64,
        attempt: u32,
        missed_pongs: u8,
        retry_timer: Option<i32>,
        heartbeat_timer: Option<i32>,
        probe_timer: Option<i32>,
        socket_closures: Vec<JsValue>,
    }

    impl WsState {
        fn clear_timers(&mut self) {
            if let Some(win) = web_sys::window() {
                if let Some(id) = self.retry_timer.take() {
                    win.clear_timeout_with_handle(id);
                }
                if let Some(id) = self.heartbeat_timer.take() {
                    win.clear_interval_with_handle(id);
                }
                if let Some(id) = self.probe_timer.take() {
                    win.clear_timeout_with_handle(id);
                }
            }
        }

        fn detach_socket(&mut self) {
            self.clear_timers();
            self.missed_pongs = 0;
            if let Some(ws) = self.socket.take() {
                ws.set_onopen(None);
                ws.set_onmessage(None);
                ws.set_onclose(None);
                ws.set_onerror(None);
                let _ = ws.close();
            }
            self.socket_closures.clear();
        }
    }

    fn dial_ws(state: &Rc<RefCell<WsState>>) {
        let (server_url, token, my_gen, events, waker) = {
            let mut st = state.borrow_mut();
            let Some((url, tok)) = st.target.clone() else {
                return;
            };
            st.detach_socket();
            st.epoch = st.epoch.wrapping_add(1);
            (url, tok, st.epoch, st.events.clone(), st.waker.clone())
        };

        let url = ws_url_for(&server_url);
        let Ok(ws) = web_sys::WebSocket::new(&url) else {
            events
                .borrow_mut()
                .push(NetEvent::Disconnected("failed to open websocket".into()));
            waker.wake();
            schedule_retry(state, my_gen);
            return;
        };
        ws.set_binary_type(web_sys::BinaryType::Arraybuffer);

        let st_open = state.clone();
        let ws_open = ws.clone();
        let token_open = token.clone();
        let onopen = Closure::wrap(Box::new(move || {
            {
                let mut st = st_open.borrow_mut();
                if st.epoch != my_gen {
                    return;
                }
                st.attempt = 0;
                st.missed_pongs = 0;
                if let Ok(auth) =
                    serde_json::to_string(&ClientFrame::Auth { token: token_open.clone() })
                {
                    let _ = ws_open.send_with_str(&auth);
                }
                st.events.borrow_mut().push(NetEvent::Connected);
                st.waker.wake();
            }
            start_heartbeat(&st_open, my_gen);
        }) as Box<dyn FnMut()>);
        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

        let st_msg = state.clone();
        let onmessage = Closure::wrap(Box::new(move |e: web_sys::MessageEvent| {
            let (events, waker) = {
                let mut st = st_msg.borrow_mut();
                if st.epoch != my_gen {
                    return;
                }
                st.missed_pongs = 0;
                if let Some(id) = st.probe_timer.take()
                    && let Some(win) = web_sys::window()
                {
                    win.clear_timeout_with_handle(id);
                }
                (st.events.clone(), st.waker.clone())
            };
            if let Some(txt) = e.data().as_string() {
                if let Ok(frame) = serde_json::from_str::<ServerFrame>(&txt) {
                    events.borrow_mut().push(NetEvent::Frame(frame));
                    waker.wake();
                }
            }
        }) as Box<dyn FnMut(_)>);
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let st_close = state.clone();
        let onclose = Closure::wrap(Box::new(move |_e: web_sys::CloseEvent| {
            let should_retry = {
                let mut st = st_close.borrow_mut();
                if st.epoch != my_gen {
                    return;
                }
                st.detach_socket();
                st.events
                    .borrow_mut()
                    .push(NetEvent::Disconnected("connection closed".into()));
                st.waker.wake();
                st.target.is_some()
            };
            if should_retry {
                schedule_retry(&st_close, my_gen);
            }
        }) as Box<dyn FnMut(_)>);
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let mut st = state.borrow_mut();
        st.socket_closures.push(onopen.into_js_value());
        st.socket_closures.push(onmessage.into_js_value());
        st.socket_closures.push(onclose.into_js_value());
        st.socket = Some(ws);
    }

    fn start_heartbeat(state: &Rc<RefCell<WsState>>, my_gen: u64) {
        let Some(win) = web_sys::window() else {
            return;
        };
        let st_hb = state.clone();
        let cb = Closure::wrap(Box::new(move || {
            let timed_out = {
                let mut st = st_hb.borrow_mut();
                if st.epoch != my_gen {
                    return;
                }
                if st.missed_pongs >= 2 {
                    st.detach_socket();
                    st.events
                        .borrow_mut()
                        .push(NetEvent::Disconnected("connection timed out".into()));
                    st.waker.wake();
                    true
                } else {
                    if let Some(ws) = &st.socket
                        && ws.ready_state() == web_sys::WebSocket::OPEN
                    {
                        if let Ok(ping) = serde_json::to_string(&ClientFrame::Ping) {
                            let _ = ws.send_with_str(&ping);
                            st.missed_pongs = st.missed_pongs.saturating_add(1);
                        }
                    }
                    false
                }
            };
            if timed_out {
                schedule_retry(&st_hb, my_gen);
            }
        }) as Box<dyn FnMut()>);
        if let Ok(id) =
            win.set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), 15_000)
        {
            let mut st = state.borrow_mut();
            st.heartbeat_timer = Some(id);
            st.socket_closures.push(cb.into_js_value());
        }
    }

    fn schedule_retry(state: &Rc<RefCell<WsState>>, my_gen: u64) {
        let Some(win) = web_sys::window() else {
            return;
        };
        let (attempt, wait_secs) = {
            let mut st = state.borrow_mut();
            if st.epoch != my_gen || st.target.is_none() {
                return;
            }
            if let Some(id) = st.retry_timer.take() {
                win.clear_timeout_with_handle(id);
            }
            st.attempt = st.attempt.saturating_add(1);
            let wait = super::backoff_secs(st.attempt);
            st.events.borrow_mut().push(NetEvent::Reconnecting {
                attempt: st.attempt,
                wait_secs: wait,
            });
            st.waker.wake();
            (st.attempt, wait)
        };
        let _ = attempt;
        let st_retry = state.clone();
        let cb = Closure::once(Box::new(move || {
            let should_dial = {
                let mut st = st_retry.borrow_mut();
                st.retry_timer = None;
                st.epoch == my_gen && st.target.is_some()
            };
            if should_dial {
                dial_ws(&st_retry);
            }
        }) as Box<dyn FnOnce()>);
        if let Ok(id) = win.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            (wait_secs * 1000) as i32,
        ) {
            state.borrow_mut().retry_timer = Some(id);
            cb.forget();
        }
    }

    fn probe_or_reconnect(state: &Rc<RefCell<WsState>>) {
        let action = {
            let mut st = state.borrow_mut();
            if st.target.is_none() {
                return;
            }
            match &st.socket {
                Some(ws) if ws.ready_state() == web_sys::WebSocket::OPEN => {
                    if let Ok(ping) = serde_json::to_string(&ClientFrame::Ping) {
                        let _ = ws.send_with_str(&ping);
                        st.missed_pongs = st.missed_pongs.max(1);
                    }
                    Some(st.epoch)
                }
                _ => {
                    st.attempt = 0;
                    None
                }
            }
        };
        match action {
            None => dial_ws(state),
            Some(my_gen) => {
                if let Some(win) = web_sys::window() {
                    if let Some(old) = state.borrow_mut().probe_timer.take() {
                        win.clear_timeout_with_handle(old);
                    }
                    let st_p = state.clone();
                    let cb = Closure::once(Box::new(move || {
                        let dead = {
                            let mut st = st_p.borrow_mut();
                            st.probe_timer = None;
                            if st.epoch == my_gen && st.missed_pongs > 0 {
                                st.detach_socket();
                                st.events.borrow_mut().push(NetEvent::Disconnected(
                                    "connection timed out".into(),
                                ));
                                st.waker.wake();
                                true
                            } else {
                                false
                            }
                        };
                        if dead {
                            dial_ws(&st_p);
                        }
                    }) as Box<dyn FnOnce()>);
                    if let Ok(id) = win.set_timeout_with_callback_and_timeout_and_arguments_0(
                        cb.as_ref().unchecked_ref(),
                        2_500,
                    ) {
                        state.borrow_mut().probe_timer = Some(id);
                        cb.forget();
                    }
                }
            }
        }
    }

    pub struct NetClient {
        waker: Waker,
        events: Rc<RefCell<Vec<NetEvent>>>,
        ws: Rc<RefCell<WsState>>,
        _env_closures: Vec<JsValue>,
    }

    impl NetClient {
        pub fn new(waker: Waker) -> Self {
            let events = Rc::new(RefCell::new(Vec::new()));
            let ws = Rc::new(RefCell::new(WsState {
                waker: waker.clone(),
                events: events.clone(),
                target: None,
                socket: None,
                epoch: 0,
                attempt: 0,
                missed_pongs: 0,
                retry_timer: None,
                heartbeat_timer: None,
                probe_timer: None,
                socket_closures: Vec::new(),
            }));
            let mut env_closures = Vec::new();
            if let Some(win) = web_sys::window() {
                let ws_on = ws.clone();
                let on_online = Closure::wrap(Box::new(move |_e: web_sys::Event| {
                    probe_or_reconnect(&ws_on);
                }) as Box<dyn FnMut(_)>);
                let _ = win.add_event_listener_with_callback(
                    "online",
                    on_online.as_ref().unchecked_ref(),
                );
                env_closures.push(on_online.into_js_value());

                let ws_focus = ws.clone();
                let on_focus = Closure::wrap(Box::new(move |_e: web_sys::Event| {
                    probe_or_reconnect(&ws_focus);
                }) as Box<dyn FnMut(_)>);
                let _ = win.add_event_listener_with_callback(
                    "focus",
                    on_focus.as_ref().unchecked_ref(),
                );
                let _ = win.add_event_listener_with_callback(
                    "pageshow",
                    on_focus.as_ref().unchecked_ref(),
                );
                env_closures.push(on_focus.into_js_value());

                if let Some(doc) = win.document() {
                    let ws_vis = ws.clone();
                    let doc_c = doc.clone();
                    let on_vis = Closure::wrap(Box::new(move |_e: web_sys::Event| {
                        if !doc_c.hidden() {
                            probe_or_reconnect(&ws_vis);
                        }
                    }) as Box<dyn FnMut(_)>);
                    let _ = doc.add_event_listener_with_callback(
                        "visibilitychange",
                        on_vis.as_ref().unchecked_ref(),
                    );
                    env_closures.push(on_vis.into_js_value());
                }
            }
            Self {
                waker,
                events,
                ws,
                _env_closures: env_closures,
            }
        }

        pub fn send(&mut self, cmd: NetCommand) {
            match cmd {
                NetCommand::Disconnect => {
                    let mut st = self.ws.borrow_mut();
                    st.target = None;
                    st.attempt = 0;
                    st.epoch = st.epoch.wrapping_add(1);
                    st.detach_socket();
                }
                NetCommand::Send(frame) => {
                    let failed = {
                        let st = self.ws.borrow();
                        match &st.socket {
                            Some(ws) if ws.ready_state() == web_sys::WebSocket::OPEN => {
                                if let Ok(json) = serde_json::to_string(&frame) {
                                    ws.send_with_str(&json).is_err()
                                } else {
                                    false
                                }
                            }
                            _ => st.target.is_some(),
                        }
                    };
                    if failed {
                        let should_dial = {
                            let mut st = self.ws.borrow_mut();
                            let had_socket = st.socket.is_some();
                            if had_socket {
                                st.detach_socket();
                                st.events.borrow_mut().push(NetEvent::Disconnected(
                                    "connection lost".into(),
                                ));
                                st.waker.wake();
                            }
                            st.target.is_some() && st.retry_timer.is_none()
                        };
                        if should_dial {
                            dial_ws(&self.ws);
                        }
                    }
                }
                NetCommand::Connect { server_url, token } => {
                    {
                        let mut st = self.ws.borrow_mut();
                        st.target = Some((server_url, token));
                        st.attempt = 0;
                    }
                    dial_ws(&self.ws);
                }
                NetCommand::ReconnectNow => {
                    {
                        let mut st = self.ws.borrow_mut();
                        st.attempt = 0;
                    }
                    dial_ws(&self.ws);
                }
                NetCommand::InspectInvite { server_url, code } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/invites/inspect");
                        let body = serde_json::to_string(&InspectInviteRequest {
                            code: code.clone(),
                        })
                        .unwrap();
                        match fetch_json::<InspectInviteResponse>(&url, "POST", None, Some(body))
                            .await
                        {
                            Ok(info) => {
                                events.borrow_mut().push(NetEvent::InviteInspected {
                                    server_url,
                                    code,
                                    info,
                                });
                            }
                            Err(message) => {
                                events.borrow_mut().push(NetEvent::InviteInspectFailed {
                                    server_url,
                                    message,
                                });
                            }
                        }
                        waker.wake();
                    });
                }
                NetCommand::RedeemInvite {
                    server_url,
                    code,
                    handle,
                    passphrase,
                    device_label,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/invites/redeem");
                        let body = serde_json::to_string(&RedeemInviteRequest {
                            code,
                            handle,
                            passphrase,
                            device_label,
                        })
                        .unwrap();
                        match fetch_json::<RedeemInviteResponse>(&url, "POST", None, Some(body))
                            .await
                        {
                            Ok(response) => {
                                events
                                    .borrow_mut()
                                    .push(NetEvent::Redeemed { server_url, response });
                            }
                            Err(err) => events.borrow_mut().push(NetEvent::Error(err)),
                        }
                        waker.wake();
                    });
                }
                NetCommand::Login {
                    server_url,
                    handle,
                    passphrase,
                    device_label,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/auth/login");
                        let body = serde_json::to_string(&LoginRequest {
                            handle,
                            passphrase,
                            device_label,
                        })
                        .unwrap();
                        match fetch_json::<RedeemInviteResponse>(&url, "POST", None, Some(body))
                            .await
                        {
                            Ok(response) => {
                                events
                                    .borrow_mut()
                                    .push(NetEvent::Redeemed { server_url, response });
                            }
                            Err(err) => events.borrow_mut().push(NetEvent::Error(err)),
                        }
                        waker.wake();
                    });
                }
                NetCommand::SetPassphrase {
                    server_url,
                    token,
                    current_passphrase,
                    new_passphrase,
                    revoke_other_devices,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/auth/passphrase");
                        let body = serde_json::to_string(&SetPassphraseRequest {
                            current_passphrase,
                            new_passphrase,
                            revoke_other_devices,
                        })
                        .unwrap();
                        match fetch_json::<()>(&url, "POST", Some(&token), Some(body)).await {
                            Ok(()) => events.borrow_mut().push(NetEvent::PassphraseUpdated),
                            Err(err) => {
                                events.borrow_mut().push(NetEvent::PassphraseFailed(err))
                            }
                        }
                        waker.wake();
                    });
                }
                NetCommand::PairDevice {
                    server_url,
                    token,
                    label,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/devices/pair");
                        let body = serde_json::to_string(&PairDeviceRequest { label }).unwrap();
                        match fetch_json::<PairDeviceResponse>(
                            &url,
                            "POST",
                            Some(&token),
                            Some(body),
                        )
                        .await
                        {
                            Ok(resp) => events.borrow_mut().push(NetEvent::Paired(resp)),
                            Err(err) => events.borrow_mut().push(NetEvent::Error(err)),
                        }
                        waker.wake();
                    });
                }
                NetCommand::UploadAttachment {
                    server_url,
                    token,
                    filename,
                    mime,
                    bytes,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/attachments");
                        match upload_multipart(&url, &token, &filename, &mime, &bytes).await {
                            Ok(att) => {
                                events.borrow_mut().push(NetEvent::AttachmentUploaded(att));
                            }
                            Err(err) => events.borrow_mut().push(NetEvent::Error(err)),
                        }
                        waker.wake();
                    });
                }
                NetCommand::DownloadAttachment {
                    server_url,
                    token,
                    attachment_id,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(
                            &server_url,
                            &format!("/api/attachments/{attachment_id}"),
                        );
                        if let Ok(bytes) = fetch_bytes(&url, &token).await {
                            events.borrow_mut().push(NetEvent::AttachmentDownloaded {
                                id: attachment_id,
                                bytes,
                            });
                            waker.wake();
                        }
                    });
                }
                NetCommand::SubmitFeedback {
                    server_url,
                    token,
                    body,
                    context,
                    attachment_ids,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/feedback");
                        let body_json = serde_json::to_string(&SubmitFeedbackRequest {
                            body,
                            context: Some(context),
                            attachment_ids,
                        })
                        .unwrap();
                        match fetch_json::<FeedbackEntry>(
                            &url,
                            "POST",
                            token.as_deref(),
                            Some(body_json),
                        )
                        .await
                        {
                            Ok(_) => events.borrow_mut().push(NetEvent::FeedbackSent),
                            Err(err) => events.borrow_mut().push(NetEvent::Error(err)),
                        }
                        waker.wake();
                    });
                }
            }
        }

        pub fn drain_events(&mut self) -> Vec<NetEvent> {
            std::mem::take(&mut *self.events.borrow_mut())
        }
    }

    async fn fetch_json<T: serde::de::DeserializeOwned>(
        url: &str,
        method: &str,
        token: Option<&str>,
        body: Option<String>,
    ) -> Result<T, String> {
        let window = web_sys::window().ok_or("no window")?;
        let opts = web_sys::RequestInit::new();
        opts.set_method(method);
        opts.set_mode(web_sys::RequestMode::Cors);
        let headers = web_sys::Headers::new().map_err(|e| format!("{e:?}"))?;
        let _ = headers.set("Content-Type", "application/json");
        if let Some(tok) = token {
            let _ = headers.set("Authorization", &format!("Bearer {tok}"));
        }
        opts.set_headers(&headers);
        if let Some(b) = body {
            opts.set_body(&JsValue::from_str(&b));
        }
        let req =
            web_sys::Request::new_with_str_and_init(url, &opts).map_err(|e| format!("{e:?}"))?;
        let resp_val = JsFuture::from(window.fetch_with_request(&req))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| "bad response")?;
        let text = JsFuture::from(resp.text().map_err(|e| format!("{e:?}"))?)
            .await
            .map_err(|e| format!("{e:?}"))?
            .as_string()
            .unwrap_or_default();
        if !resp.ok() {
            let msg = serde_json::from_str::<ErrorResponse>(&text)
                .map(|e| e.message)
                .unwrap_or(text);
            return Err(msg);
        }
        let json_text = if text.trim().is_empty() {
            "null"
        } else {
            text.as_str()
        };
        serde_json::from_str(json_text).map_err(|e| e.to_string())
    }

    async fn upload_multipart(
        url: &str,
        token: &str,
        filename: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<vibecord_proto::Attachment, String> {
        let window = web_sys::window().ok_or("no window")?;
        let array = js_sys::Uint8Array::from(bytes);
        let parts = js_sys::Array::of1(&array.buffer());
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type(mime);
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag)
            .map_err(|e| format!("{e:?}"))?;
        let form = web_sys::FormData::new().map_err(|e| format!("{e:?}"))?;
        form.append_with_blob_and_filename("file", &blob, filename)
            .map_err(|e| format!("{e:?}"))?;
        let opts = web_sys::RequestInit::new();
        opts.set_method("POST");
        let headers = web_sys::Headers::new().map_err(|e| format!("{e:?}"))?;
        let _ = headers.set("Authorization", &format!("Bearer {token}"));
        opts.set_headers(&headers);
        opts.set_body(&form);
        let req =
            web_sys::Request::new_with_str_and_init(url, &opts).map_err(|e| format!("{e:?}"))?;
        let resp_val = JsFuture::from(window.fetch_with_request(&req))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| "bad response")?;
        let text = JsFuture::from(resp.text().map_err(|e| format!("{e:?}"))?)
            .await
            .map_err(|e| format!("{e:?}"))?
            .as_string()
            .unwrap_or_default();
        if !resp.ok() {
            if resp.status() == 413 {
                return Err(format!(
                    "File too large — max upload size is {} MiB",
                    vibecord_proto::MAX_ATTACHMENT_BYTES / (1024 * 1024)
                ));
            }
            if let Ok(parsed) = serde_json::from_str::<ErrorResponse>(&text) {
                return Err(parsed.message);
            }
            return Err(if text.trim().is_empty() {
                format!("Upload failed (HTTP {})", resp.status())
            } else {
                text
            });
        }
        let parsed: UploadAttachmentResponse =
            serde_json::from_str(&text).map_err(|e| e.to_string())?;
        Ok(parsed.attachment)
    }

    async fn fetch_bytes(url: &str, token: &str) -> Result<Vec<u8>, String> {
        let window = web_sys::window().ok_or("no window")?;
        let opts = web_sys::RequestInit::new();
        opts.set_method("GET");
        let headers = web_sys::Headers::new().map_err(|e| format!("{e:?}"))?;
        let _ = headers.set("Authorization", &format!("Bearer {token}"));
        opts.set_headers(&headers);
        let req =
            web_sys::Request::new_with_str_and_init(url, &opts).map_err(|e| format!("{e:?}"))?;
        let resp_val = JsFuture::from(window.fetch_with_request(&req))
            .await
            .map_err(|e| format!("{e:?}"))?;
        let resp: web_sys::Response = resp_val.dyn_into().map_err(|_| "bad response")?;
        if !resp.ok() {
            return Err("download failed".into());
        }
        let buf = JsFuture::from(resp.array_buffer().map_err(|e| format!("{e:?}"))?)
            .await
            .map_err(|e| format!("{e:?}"))?;
        Ok(js_sys::Uint8Array::new(&buf).to_vec())
    }
}

pub use imp::NetClient;
