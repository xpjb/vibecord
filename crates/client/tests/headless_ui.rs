use chad::{Config, Headless};
use vibenet_client::{FontPack, VibenetApp};
use vibenet_proto::{Channel, ChannelKind, Member, MemberKind, Message, Thread};

#[test]
fn headless_paint_walk_renders_modal_chat_bubbles_and_forum() {
    let mut app = Headless::new(
        Config {
            size: (1024, 680),
            ..Default::default()
        },
        |ctx| {
            let fonts = FontPack::load_native()?;
            VibenetApp::new(ctx, fonts)
        },
    )
    .expect("create headless vibenet app");

    // 1. Invite modal renders non-uniform pixels.
    app.step(1.0 / 60.0);
    let modal_rgba = app.read_rgba8().expect("read modal frame");
    assert_eq!(modal_rgba.len(), 1024 * 680 * 4);
    assert!(modal_rgba.chunks_exact(4).any(|px| px != &modal_rgba[..4]));

    // 2. Chat bubbles + Barkdown Markdown render cleanly.
    let me = Member {
        id: "m1".into(),
        handle: "patrick".into(),
        kind: MemberKind::User,
        created_at: 1_700_000_000,
    };
    let peer = Member {
        id: "m2".into(),
        handle: "alex".into(),
        kind: MemberKind::User,
        created_at: 1_700_000_000,
    };
    let bot = Member {
        id: "m3".into(),
        handle: "vibe_bot".into(),
        kind: MemberKind::Bot,
        created_at: 1_700_000_000,
    };
    let channels = vec![
        Channel {
            id: "c1".into(),
            name: "general".into(),
            kind: ChannelKind::Text,
            topic: "Main hangout".into(),
            position: 0,
            created_at: 1_700_000_000,
        },
        Channel {
            id: "c2".into(),
            name: "ideas".into(),
            kind: ChannelKind::Forum,
            topic: "Threaded discussions".into(),
            position: 1,
            created_at: 1_700_000_000,
        },
    ];
    let messages = vec![
        Message {
            id: "msg1".into(),
            channel_id: "c1".into(),
            thread_id: None,
            seq: 1,
            author_id: "m2".into(),
            body: "Welcome to **Vibenet**! Here is `inline_code` and a list:\n\n- Single node\n- Tailnet admin\n- First-class bots".into(),
            attachments: vec![],
            created_at: 1_700_000_010,
            edited_at: None,
        },
        Message {
            id: "msg2".into(),
            channel_id: "c1".into(),
            thread_id: None,
            seq: 2,
            author_id: "m1".into(),
            body: "Looks crisp with Sanscale grayscale text quality!".into(),
            attachments: vec![],
            created_at: 1_700_000_020,
            edited_at: None,
        },
        Message {
            id: "msg3".into(),
            channel_id: "c1".into(),
            thread_id: None,
            seq: 3,
            author_id: "m3".into(),
            body: "pong! (`vibenet` bot wire protocol active)".into(),
            attachments: vec![],
            created_at: 1_700_000_030,
            edited_at: None,
        },
    ];
    let threads = vec![Thread {
        id: "t1".into(),
        channel_id: "c2".into(),
        title: "P2P WebRTC voice architecture".into(),
        author_id: "m1".into(),
        created_at: 1_700_000_050,
        last_message_at: 1_700_000_060,
        message_count: 3,
    }];

    app.app
        .inject_demo_state(me, peer, bot, channels, messages, threads);
    app.step(1.0 / 60.0);
    let chat_rgba = app.read_rgba8().expect("read chat frame");
    assert_ne!(chat_rgba, modal_rgba);

    // 3. Forum thread list renders cleanly.
    app.app.select_channel_by_index(1);
    app.step(1.0 / 60.0);
    let forum_rgba = app.read_rgba8().expect("read forum frame");
    assert_ne!(forum_rgba, chat_rgba);
}
