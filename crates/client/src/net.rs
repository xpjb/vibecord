use vibenet_proto::{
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
        device_label: String,
    },
    Connect {
        server_url: String,
        token: String,
    },
    Disconnect,
    Send(ClientFrame),
    SendBinary(Vec<u8>),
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamCodec {
    Jpeg,
    H264,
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
    Disconnected(String),
    Frame(ServerFrame),
    Paired(PairDeviceResponse),
    AttachmentUploaded(Attachment),
    AttachmentDownloaded {
        id: String,
        bytes: Vec<u8>,
    },
    StreamFrame {
        device_id: String,
        codec: StreamCodec,
        keyframe: bool,
        data: Vec<u8>,
    },
    FeedbackSent,
    Error(String),
}

pub fn decode_stream_packet(bytes: &[u8]) -> Option<(String, StreamCodec, bool, Vec<u8>)> {
    match *bytes.first()? {
        0x01 => {
            if bytes.len() < 4 {
                return None;
            }
            let id_len = u16::from_be_bytes([bytes[1], bytes[2]]) as usize;
            if bytes.len() <= 3 + id_len {
                return None;
            }
            let device_id = std::str::from_utf8(&bytes[3..3 + id_len]).ok()?.to_owned();
            Some((device_id, StreamCodec::Jpeg, true, bytes[3 + id_len..].to_vec()))
        }
        0x02 => {
            if bytes.len() < 5 {
                return None;
            }
            let keyframe = (bytes[1] & 1) != 0;
            let id_len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
            if bytes.len() <= 4 + id_len {
                return None;
            }
            let device_id = std::str::from_utf8(&bytes[4..4 + id_len]).ok()?.to_owned();
            Some((device_id, StreamCodec::H264, keyframe, bytes[4 + id_len..].to_vec()))
        }
        _ => None,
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
    use super::{NetCommand, NetEvent, decode_stream_packet, http_url_for, ws_url_for};
    use chad::Waker;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::mpsc;
    use tokio::sync::mpsc as async_mpsc;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use vibenet_proto::{
        ClientFrame, ErrorResponse, FeedbackEntry, InspectInviteRequest, InspectInviteResponse,
        PairDeviceRequest, PairDeviceResponse, RedeemInviteRequest, RedeemInviteResponse,
        ServerFrame, SubmitFeedbackRequest, UploadAttachmentResponse,
    };

    enum WsOut {
        Frame(ClientFrame),
        Binary(Vec<u8>),
    }

    pub struct NetClient {
        cmd_tx: async_mpsc::UnboundedSender<NetCommand>,
        ev_rx: mpsc::Receiver<NetEvent>,
    }

    impl NetClient {
        pub fn new(waker: Waker) -> Self {
            let (cmd_tx, mut cmd_rx) = async_mpsc::unbounded_channel::<NetCommand>();
            let (ev_tx, ev_rx) = mpsc::channel::<NetEvent>();

            std::thread::Builder::new()
                .name("vibenet-net".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("build tokio runtime");
                    rt.block_on(async move {
                        let http = reqwest::Client::new();
                        let mut ws_tx_opt: Option<async_mpsc::UnboundedSender<WsOut>> = None;
                        let mut ws_task: Option<tokio::task::JoinHandle<()>> = None;

                        while let Some(cmd) = cmd_rx.recv().await {
                            match cmd {
                                NetCommand::Disconnect => {
                                    ws_tx_opt = None;
                                    if let Some(handle) = ws_task.take() {
                                        handle.abort();
                                    }
                                }
                                NetCommand::Send(frame) => {
                                    if let Some(tx) = &ws_tx_opt {
                                        let _ = tx.send(WsOut::Frame(frame));
                                    }
                                }
                                NetCommand::SendBinary(bytes) => {
                                    if let Some(tx) = &ws_tx_opt {
                                        let _ = tx.send(WsOut::Binary(bytes));
                                    }
                                }
                                NetCommand::Connect { server_url, token } => {
                                    drop(ws_tx_opt.take());
                                    if let Some(handle) = ws_task.take() {
                                        handle.abort();
                                    }
                                    let (out_tx, mut out_rx) =
                                        async_mpsc::unbounded_channel::<WsOut>();
                                    ws_tx_opt = Some(out_tx);
                                    let ev_tx_c = ev_tx.clone();
                                    let waker_c = waker.clone();
                                    let url = ws_url_for(&server_url);

                                    ws_task = Some(tokio::spawn(async move {
                                        let connect_res =
                                            tokio_tungstenite::connect_async(&url).await;
                                        let (ws, _) = match connect_res {
                                            Ok(v) => v,
                                            Err(err) => {
                                                let _ = ev_tx_c.send(NetEvent::Disconnected(
                                                    format!("connect failed: {err}"),
                                                ));
                                                waker_c.wake();
                                                return;
                                            }
                                        };
                                        let (mut sink, mut stream) = ws.split();
                                        let auth_json = serde_json::to_string(&ClientFrame::Auth {
                                            token,
                                        })
                                        .unwrap();
                                        if sink.send(WsMessage::Text(auth_json.into())).await.is_err()
                                        {
                                            let _ = ev_tx_c.send(NetEvent::Disconnected(
                                                "failed to send auth".into(),
                                            ));
                                            waker_c.wake();
                                            return;
                                        }
                                        let _ = ev_tx_c.send(NetEvent::Connected);
                                        waker_c.wake();

                                        let writer = tokio::spawn(async move {
                                            while let Some(out) = out_rx.recv().await {
                                                let msg = match out {
                                                    WsOut::Frame(frame) => {
                                                        let Ok(json) = serde_json::to_string(&frame)
                                                        else {
                                                            continue;
                                                        };
                                                        WsMessage::Text(json.into())
                                                    }
                                                    WsOut::Binary(bytes) => {
                                                        WsMessage::Binary(bytes.into())
                                                    }
                                                };
                                                if sink.send(msg).await.is_err() {
                                                    break;
                                                }
                                            }
                                        });

                                        while let Some(msg) = stream.next().await {
                                            match msg {
                                                Ok(WsMessage::Text(text)) => {
                                                    if let Ok(frame) =
                                                        serde_json::from_str::<ServerFrame>(&text)
                                                    {
                                                        let _ = ev_tx_c.send(NetEvent::Frame(frame));
                                                        waker_c.wake();
                                                    }
                                                }
                                                Ok(WsMessage::Binary(bytes)) => {
                                                    if let Some((device_id, codec, keyframe, data)) =
                                                        decode_stream_packet(&bytes)
                                                    {
                                                        let _ = ev_tx_c.send(NetEvent::StreamFrame {
                                                            device_id,
                                                            codec,
                                                            keyframe,
                                                            data,
                                                        });
                                                        waker_c.wake();
                                                    }
                                                }
                                                Ok(WsMessage::Close(_)) | Err(_) => break,
                                                _ => {}
                                            }
                                        }
                                        writer.abort();
                                        let _ = ev_tx_c.send(NetEvent::Disconnected(
                                            "connection closed".into(),
                                        ));
                                        waker_c.wake();
                                    }));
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
                                                let msg = resp
                                                    .json::<ErrorResponse>()
                                                    .await
                                                    .map(|e| e.message)
                                                    .unwrap_or_else(|_| "upload failed".into());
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
    use super::{NetCommand, NetEvent, decode_stream_packet, http_url_for, ws_url_for};
    use chad::Waker;
    use std::{cell::RefCell, rc::Rc};
    use vibenet_proto::{
        ClientFrame, ErrorResponse, FeedbackEntry, InspectInviteRequest, InspectInviteResponse,
        PairDeviceRequest, PairDeviceResponse, RedeemInviteRequest, RedeemInviteResponse,
        ServerFrame, SubmitFeedbackRequest, UploadAttachmentResponse,
    };
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use wasm_bindgen_futures::JsFuture;

    pub struct NetClient {
        waker: Waker,
        events: Rc<RefCell<Vec<NetEvent>>>,
        socket: Option<web_sys::WebSocket>,
        _closures: Vec<JsValue>,
    }

    impl NetClient {
        pub fn new(waker: Waker) -> Self {
            Self {
                waker,
                events: Rc::new(RefCell::new(Vec::new())),
                socket: None,
                _closures: Vec::new(),
            }
        }

        pub fn send(&mut self, cmd: NetCommand) {
            match cmd {
                NetCommand::Disconnect => {
                    if let Some(ws) = self.socket.take() {
                        let _ = ws.close();
                    }
                    self._closures.clear();
                }
                NetCommand::Send(frame) => {
                    if let Some(ws) = &self.socket {
                        if let Ok(json) = serde_json::to_string(&frame) {
                            let _ = ws.send_with_str(&json);
                        }
                    }
                }
                NetCommand::SendBinary(bytes) => {
                    if let Some(ws) = &self.socket {
                        let _ = ws.send_with_u8_array(&bytes);
                    }
                }
                NetCommand::Connect { server_url, token } => {
                    if let Some(ws) = self.socket.take() {
                        let _ = ws.close();
                    }
                    self._closures.clear();

                    let url = ws_url_for(&server_url);
                    let Ok(ws) = web_sys::WebSocket::new(&url) else {
                        self.push(NetEvent::Disconnected("failed to open websocket".into()));
                        return;
                    };
                    ws.set_binary_type(web_sys::BinaryType::Arraybuffer);

                    let events_open = self.events.clone();
                    let waker_open = self.waker.clone();
                    let ws_open = ws.clone();
                    let onopen = Closure::wrap(Box::new(move || {
                        if let Ok(auth) =
                            serde_json::to_string(&ClientFrame::Auth { token: token.clone() })
                        {
                            let _ = ws_open.send_with_str(&auth);
                        }
                        events_open.borrow_mut().push(NetEvent::Connected);
                        waker_open.wake();
                    }) as Box<dyn FnMut()>);
                    ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

                    let events_msg = self.events.clone();
                    let waker_msg = self.waker.clone();
                    let onmessage = Closure::wrap(Box::new(move |e: web_sys::MessageEvent| {
                        if let Some(txt) = e.data().as_string() {
                            if let Ok(frame) = serde_json::from_str::<ServerFrame>(&txt) {
                                events_msg.borrow_mut().push(NetEvent::Frame(frame));
                                waker_msg.wake();
                            }
                        } else if let Ok(buf) = e.data().dyn_into::<js_sys::ArrayBuffer>() {
                            let bytes = js_sys::Uint8Array::new(&buf).to_vec();
                            if let Some((device_id, codec, keyframe, data)) =
                                decode_stream_packet(&bytes)
                            {
                                events_msg.borrow_mut().push(NetEvent::StreamFrame {
                                    device_id,
                                    codec,
                                    keyframe,
                                    data,
                                });
                                waker_msg.wake();
                            }
                        }
                    }) as Box<dyn FnMut(_)>);
                    ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

                    let events_close = self.events.clone();
                    let waker_close = self.waker.clone();
                    let onclose = Closure::wrap(Box::new(move |_e: web_sys::CloseEvent| {
                        events_close
                            .borrow_mut()
                            .push(NetEvent::Disconnected("connection closed".into()));
                        waker_close.wake();
                    }) as Box<dyn FnMut(_)>);
                    ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

                    self._closures.push(onopen.into_js_value());
                    self._closures.push(onmessage.into_js_value());
                    self._closures.push(onclose.into_js_value());
                    self.socket = Some(ws);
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
                    device_label,
                } => {
                    let events = self.events.clone();
                    let waker = self.waker.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let url = http_url_for(&server_url, "/api/invites/redeem");
                        let body = serde_json::to_string(&RedeemInviteRequest {
                            code,
                            handle,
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

        fn push(&self, ev: NetEvent) {
            self.events.borrow_mut().push(ev);
            self.waker.wake();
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
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    async fn upload_multipart(
        url: &str,
        token: &str,
        filename: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<vibenet_proto::Attachment, String> {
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
            return Err(text);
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
