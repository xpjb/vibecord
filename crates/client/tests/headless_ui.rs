use chad::{Config, Headless};
use vibecord_client::{FontPack, VibecordApp};
use vibecord_proto::{
    Channel, ChannelKind, Member, MemberKind, Message, ReactionGroup, Thread, VoiceParticipant,
};

#[test]
fn headless_paint_walk_renders_modal_chat_bubbles_and_forum() {
    let mut app = Headless::new(
        Config {
            size: (1180, 740),
            ..Default::default()
        },
        |ctx| {
            let fonts = FontPack::load_native()?;
            VibecordApp::new(ctx, fonts)
        },
    )
    .expect("create headless vibenet app");

    // 1. Invite modal renders non-uniform pixels.
    app.step(1.0 / 60.0);
    let modal_rgba = app.read_rgba8().expect("read modal frame");
    assert_eq!(modal_rgba.len(), 1180 * 740 * 4);
    assert!(modal_rgba.chunks_exact(4).any(|px| px != &modal_rgba[..4]));

    // 2. Chat bubbles + avatars + reply quote + reactions + voice participants + Barkdown Markdown.
    let me = Member {
        id: "m1".into(),
        handle: "patrick".into(),
        kind: MemberKind::User,
        created_at: 1_700_000_000,
        avatar_attachment_id: None,
    };
    let peer = Member {
        id: "m2".into(),
        handle: "alex".into(),
        kind: MemberKind::User,
        created_at: 1_700_000_000,
        avatar_attachment_id: None,
    };
    let bot = Member {
        id: "m3".into(),
        handle: "qwenbot".into(),
        kind: MemberKind::Bot,
        created_at: 1_700_000_000,
        avatar_attachment_id: None,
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
        Channel {
            id: "c3".into(),
            name: "lounge".into(),
            kind: ChannelKind::Voice,
            topic: "Voice & screen share".into(),
            position: 2,
            created_at: 1_700_000_000,
        },
    ];
    let messages = vec![
        Message {
            id: "msg1".into(),
            channel_id: "c1".into(),
            thread_id: None,
            reply_to: None,
            seq: 1,
            author_id: "m2".into(),
            body: "Welcome to **Vibenet**! Here is `inline_code` and a list:\n\n- Single node behind Caddy TLS\n- Tailnet admin + one-time invites\n- First-class bots & forums".into(),
            attachments: vec![],
            reactions: vec![
                ReactionGroup {
                    emoji: "+1".into(),
                    member_ids: vec!["m1".into(), "m3".into()],
                },
                ReactionGroup {
                    emoji: "fire".into(),
                    member_ids: vec!["m2".into()],
                },
            ],
            created_at: 1_700_000_010,
            edited_at: None,
            pinned: true,
        },
        Message {
            id: "msg2".into(),
            channel_id: "c1".into(),
            thread_id: None,
            reply_to: Some("msg1".into()),
            seq: 2,
            author_id: "m1".into(),
            body: "Hey @qwenbot — looks super crisp with Sanscale grayscale text quality!".into(),
            attachments: vec![],
            reactions: vec![],
            created_at: 1_700_000_020,
            edited_at: Some(1_700_000_025),
            pinned: false,
        },
        Message {
            id: "msg3".into(),
            channel_id: "c1".into(),
            thread_id: None,
            reply_to: Some("msg2".into()),
            seq: 3,
            author_id: "m3".into(),
            body: "Online and speaking `vibecord-proto` natively! Ask me anything or drop an image.\n\nSources:\n[1] [Vibenet Repo](https://example.com)".into(),
            attachments: vec![],
            reactions: vec![ReactionGroup {
                emoji: "+1".into(),
                member_ids: vec!["m1".into()],
            }],
            created_at: 1_700_000_030,
            edited_at: None,
            pinned: false,
        },
    ];
    let threads = vec![
        Thread {
            id: "t1".into(),
            channel_id: "c2".into(),
            title: "P2P WebRTC voice & 60fps screen share".into(),
            author_id: "m1".into(),
            created_at: 1_700_000_050,
            last_message_at: 1_700_000_060,
            message_count: 4,
            thumbnail_attachment_id: None,
            excerpt: "Let's test WebRTC voice and H.264 streaming.".into(),
        },
        Thread {
            id: "t2".into(),
            channel_id: "c2".into(),
            title: "Porting qwenbot to Vibenet wire protocol".into(),
            author_id: "m2".into(),
            created_at: 1_700_000_040,
            last_message_at: 1_700_000_055,
            message_count: 2,
            thumbnail_attachment_id: None,
            excerpt: "First-class bot integration over WebSocket.".into(),
        },
    ];
    let voice_participants = vec![
        VoiceParticipant {
            channel_id: "c3".into(),
            member_id: "m1".into(),
            device_id: "dev-self".into(),
            muted: false,
            deafened: false,
            streaming: false,
        },
        VoiceParticipant {
            channel_id: "c3".into(),
            member_id: "m2".into(),
            device_id: "dev-alex".into(),
            muted: false,
            deafened: false,
            streaming: true,
        },
    ];

    app.app.inject_demo_state(
        "Leeknet",
        me,
        peer,
        bot,
        channels,
        messages,
        threads,
        voice_participants,
    );
    app.step(1.0 / 60.0);
    let chat_rgba = app.read_rgba8().expect("read chat frame");
    assert_ne!(chat_rgba, modal_rgba);

    // 3. Real H.264 encode -> decode -> GPU YUV420 shader live stream stage renders cleanly.
    let (sw, sh) = (320usize, 180usize);
    let mut rgb = vec![0u8; sw * sh * 3];
    for y in 0..sh {
        for x in 0..sw {
            let i = (y * sw + x) * 3;
            rgb[i] = ((x * 255) / sw) as u8;
            rgb[i + 1] = ((y * 255) / sh) as u8;
            rgb[i + 2] = 180;
        }
    }
    let yuv = openh264::formats::YUVBuffer::from_rgb8_source(
        openh264::formats::RgbSliceU8::new(&rgb, (sw, sh)),
    );
    let mut enc = openh264::encoder::Encoder::new().expect("openh264 encoder");
    let bs = enc.encode(&yuv).expect("encode h264 frame");
    let annex_b = bs.to_vec();
    assert!(!annex_b.is_empty());
    assert!(app.app.inject_demo_h264_stream(&app.ctx, "dev-alex", &annex_b));
    app.step(1.0 / 60.0);
    let stream_rgba = app.read_rgba8().expect("read live stream frame");
    assert_ne!(stream_rgba, chat_rgba);

    // 4. Forum thread list renders cleanly.
    app.app.select_channel_by_index(1);
    app.step(1.0 / 60.0);
    let forum_rgba = app.read_rgba8().expect("read forum frame");
    assert_ne!(forum_rgba, stream_rgba);

    if let Ok(dir) = std::env::var("VIBENET_DUMP_SCREENSHOTS") {
        let dir = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&dir);
        image::save_buffer(
            dir.join("chat.png"),
            &chat_rgba,
            1180,
            740,
            image::ColorType::Rgba8,
        )
        .expect("save chat.png");
        image::save_buffer(
            dir.join("forum.png"),
            &forum_rgba,
            1180,
            740,
            image::ColorType::Rgba8,
        )
        .expect("save forum.png");
    }
}
