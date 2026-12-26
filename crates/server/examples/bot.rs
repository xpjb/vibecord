use futures_util::{SinkExt, StreamExt};
use std::{env, fs, path::PathBuf};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use vibecord_proto::{
    ClientFrame, RedeemInviteRequest, RedeemInviteResponse, ServerFrame,
};

#[tokio::main]
async fn main() {
    let mut server = "http://127.0.0.1:8080".to_owned();
    let mut invite: Option<String> = None;
    let mut handle = "vibe_bot".to_owned();
    let mut token_file = PathBuf::from("bot-token.txt");

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--server" => server = args.next().expect("--server URL"),
            "--invite" => invite = Some(args.next().expect("--invite CODE")),
            "--handle" => handle = args.next().expect("--handle NAME"),
            "--token-file" => token_file = PathBuf::from(args.next().expect("--token-file PATH")),
            _ => {
                eprintln!("usage: bot [--server URL] [--invite CODE] [--handle NAME] [--token-file PATH]");
                std::process::exit(2);
            }
        }
    }

    let token = if let Ok(existing) = fs::read_to_string(&token_file) {
        existing.trim().to_owned()
    } else if let Some(code) = invite {
        let http = reqwest::Client::new();
        let url = format!("{}/api/invites/redeem", server.trim_end_matches('/'));
        let resp = http
            .post(&url)
            .json(&RedeemInviteRequest {
                code,
                handle: Some(handle.clone()),
                passphrase: None,
                device_label: "bot-cli".into(),
            })
            .send()
            .await
            .expect("redeem request");
        assert!(resp.status().is_success(), "redeem failed: {}", resp.status());
        let parsed: RedeemInviteResponse = resp.json().await.expect("parse redeem response");
        fs::write(&token_file, &parsed.access_token).expect("save bot token");
        eprintln!("redeemed bot invite as @{}", parsed.member.handle);
        parsed.access_token
    } else {
        eprintln!("provide --invite CODE on first run (or an existing --token-file)");
        std::process::exit(2);
    };

    let ws_url = if let Some(rest) = server.strip_prefix("https://") {
        format!("wss://{}/ws", rest.trim_end_matches('/'))
    } else if let Some(rest) = server.strip_prefix("http://") {
        format!("ws://{}/ws", rest.trim_end_matches('/'))
    } else {
        format!("ws://{}/ws", server.trim_end_matches('/'))
    };

    let (ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect ws");
    let (mut sink, mut stream) = ws.split();

    let auth = serde_json::to_string(&ClientFrame::Auth { token }).unwrap();
    sink.send(WsMessage::Text(auth.into()))
        .await
        .expect("send auth");

    let mut self_id = String::new();
    while let Some(Ok(WsMessage::Text(text))) = stream.next().await {
        let Ok(frame) = serde_json::from_str::<ServerFrame>(&text) else {
            continue;
        };
        match frame {
            ServerFrame::Hello { member, channels, .. } => {
                self_id = member.id;
                eprintln!(
                    "bot online as @{} ({} channels)",
                    member.handle,
                    channels.len()
                );
            }
            ServerFrame::MessageCreated { message, .. } if message.author_id != self_id => {
                if message.body.trim() == "!ping" {
                    let reply = ClientFrame::SendMessage {
                        channel_id: message.channel_id,
                        thread_id: message.thread_id,
                        reply_to: Some(message.id),
                        body: "pong! (`vibenet` bot wire protocol active)".into(),
                        attachment_ids: Vec::new(),
                        client_nonce: None,
                    };
                    let _ = sink
                        .send(WsMessage::Text(serde_json::to_string(&reply).unwrap().into()))
                        .await;
                }
            }
            ServerFrame::ThreadCreated {
                thread,
                first_message,
                ..
            } if first_message.author_id != self_id => {
                if first_message.body.contains("!bot") {
                    let reply = ClientFrame::SendMessage {
                        channel_id: thread.channel_id,
                        thread_id: Some(thread.id),
                        reply_to: Some(first_message.id),
                        body: format!("Tracking thread **{}**.", thread.title),
                        attachment_ids: Vec::new(),
                        client_nonce: None,
                    };
                    let _ = sink
                        .send(WsMessage::Text(serde_json::to_string(&reply).unwrap().into()))
                        .await;
                }
            }
            ServerFrame::Error { code, message } => {
                eprintln!("server error ({code}): {message}");
            }
            _ => {}
        }
    }
}
