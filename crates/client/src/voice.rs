use crate::video::YuvFrame;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    process::{Child, ChildStdin, Stdio},
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use str0m::{
    Candidate, Event, Input, Output, Rtc, RtcConfig,
    change::{SdpAnswer, SdpOffer, SdpPendingOffer},
    format::Codec,
    media::{Direction, Frequency, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive},
};
use vibecord_proto::{IceServer, RtcSessionDesc, RtcSignalPayload};

const OPUS_RATE: u32 = 48_000;
const OPUS_FRAME: usize = 960; // 20 ms at 48 kHz mono
const VAD_RMS_THRESHOLD: f32 = 0.018;
const VAD_HOLD_FRAMES: u8 = 16; // ~320 ms hold at 20 ms/frame

static CRYPTO_INIT: Once = Once::new();

pub type SignalCb = Arc<dyn Fn(String, RtcSignalPayload) + Send + Sync>;
pub type SpeakingCb = Arc<dyn Fn(String, bool) + Send + Sync>;
pub type VideoFrameCb = Arc<dyn Fn(String, YuvFrame) + Send + Sync>;
pub type StreamChangedCb = Arc<dyn Fn(bool) + Send + Sync>;

enum Cmd {
    SyncPeers(Vec<String>),
    Signal {
        from_device_id: String,
        payload: RtcSignalPayload,
    },
    VideoAccessUnit(Vec<u8>),
    Stop,
}

struct H264DecoderPipe {
    child: Child,
    stdin: Option<ChildStdin>,
    _reader: JoinHandle<()>,
}

impl H264DecoderPipe {
    fn spawn(peer_id: String, on_video: VideoFrameCb) -> Option<Self> {
        let mut child = crate::platform::no_window_cmd("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-flags",
                "low_delay",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "yuv4mpegpipe",
                "-pix_fmt",
                "yuv420p",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take()?;
        let reader = thread::Builder::new()
            .name("vibecord-y4m-rx".into())
            .spawn(move || {
                let mut r = BufReader::new(stdout);
                let mut header = String::new();
                if r.read_line(&mut header).unwrap_or(0) == 0 {
                    return;
                }
                let mut w = 0u32;
                let mut h = 0u32;
                for tok in header.split_whitespace() {
                    if let Some(v) = tok.strip_prefix('W') {
                        w = v.parse().unwrap_or(0);
                    } else if let Some(v) = tok.strip_prefix('H') {
                        h = v.parse().unwrap_or(0);
                    }
                }
                if w < 2 || h < 2 {
                    return;
                }
                let y_len = (w as usize) * (h as usize);
                let c_len = ((w / 2) as usize) * ((h / 2) as usize);
                let mut line = String::new();
                loop {
                    line.clear();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    if !line.starts_with("FRAME") {
                        break;
                    }
                    let mut y = vec![0u8; y_len];
                    let mut u = vec![0u8; c_len];
                    let mut v = vec![0u8; c_len];
                    if r.read_exact(&mut y).is_err()
                        || r.read_exact(&mut u).is_err()
                        || r.read_exact(&mut v).is_err()
                    {
                        break;
                    }
                    on_video(
                        peer_id.clone(),
                        YuvFrame {
                            width: w,
                            height: h,
                            y,
                            u,
                            v,
                        },
                    );
                }
            })
            .ok()?;
        Some(Self {
            child,
            stdin,
            _reader: reader,
        })
    }

    fn write_annex_b(&mut self, data: &[u8]) {
        if let Some(stdin) = self.stdin.as_mut() {
            if stdin.write_all(data).is_err() {
                self.stdin = None;
            }
        }
    }
}

impl Drop for H264DecoderPipe {
    fn drop(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Peer {
    rtc: Rtc,
    connected: bool,
    sdp_established: bool,
    audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
    pending_offer: Option<SdpPendingOffer>,
    pending_candidates: Vec<Candidate>,
    decoder: OpusDecoder,
    video_decoder: Option<H264DecoderPipe>,
    rtp_audio_samples: u64,
    rtp_video_pts: u64,
    speaking: bool,
    vad_hold: u8,
}

pub struct DesktopVoice {
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
    stop_share: Option<Arc<AtomicBool>>,
    on_stream_changed: Option<StreamChangedCb>,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
}

impl Default for DesktopVoice {
    fn default() -> Self {
        Self {
            cmd_tx: None,
            thread: None,
            stop_share: None,
            on_stream_changed: None,
            muted: Arc::new(AtomicBool::new(false)),
            deafened: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl DesktopVoice {
    pub fn start(
        &mut self,
        self_device_id: String,
        ice_servers: Vec<IceServer>,
        initial_peers: Vec<String>,
        on_signal: SignalCb,
        on_speaking: SpeakingCb,
        on_video_frame: VideoFrameCb,
        on_stream_changed: StreamChangedCb,
    ) {
        self.stop();
        CRYPTO_INIT.call_once(|| {
            str0m::crypto::from_feature_flags().install_process_default();
        });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let _ = cmd_tx.send(Cmd::SyncPeers(initial_peers));
        let muted = self.muted.clone();
        let deafened = self.deafened.clone();
        self.on_stream_changed = Some(on_stream_changed);
        let handle = thread::Builder::new()
            .name("vibecord-voice".into())
            .spawn(move || {
                run_voice_loop(
                    self_device_id,
                    ice_servers,
                    cmd_rx,
                    muted,
                    deafened,
                    on_signal,
                    on_speaking,
                    on_video_frame,
                );
            })
            .ok();
        self.cmd_tx = Some(cmd_tx);
        self.thread = handle;
    }

    pub fn sync_peers(&self, peer_ids: &[String]) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(Cmd::SyncPeers(peer_ids.to_vec()));
        }
    }

    pub fn handle_signal(&self, from_device_id: &str, payload: &RtcSignalPayload) {
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(Cmd::Signal {
                from_device_id: from_device_id.to_owned(),
                payload: payload.clone(),
            });
        }
    }

    pub fn toggle_screen_share(&mut self) -> Result<bool, String> {
        if let Some(flag) = self.stop_share.take() {
            flag.store(true, Ordering::Relaxed);
            if let Some(cb) = &self.on_stream_changed {
                cb(false);
            }
            return Ok(false);
        }
        let Some(cmd_tx) = self.cmd_tx.clone() else {
            return Err("Join a voice channel first".into());
        };
        let on_changed = self.on_stream_changed.clone();
        let mut child = spawn_ffmpeg_screen_capture()?;
        let Some(mut stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Failed to capture ffmpeg output".into());
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        self.stop_share = Some(stop);
        if let Some(cb) = &on_changed {
            cb(true);
        }
        thread::Builder::new()
            .name("vibecord-screen-tx".into())
            .spawn(move || {
                let mut raw = Vec::<u8>::with_capacity(128 * 1024);
                let mut au = Vec::<u8>::with_capacity(64 * 1024);
                let mut chunk = [0u8; 16384];
                while !stop_bg.load(Ordering::Relaxed) {
                    match stdout.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            raw.extend_from_slice(&chunk[..n]);
                            drain_annex_b_aus(&mut raw, &mut au, &cmd_tx);
                        }
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                if let Some(cb) = &on_changed {
                    cb(false);
                }
            })
            .map_err(|e| format!("Screen share thread failed: {e}"))?;
        Ok(true)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.deafened.store(deafened, Ordering::Relaxed);
    }

    pub fn stop(&mut self) {
        if let Some(flag) = self.stop_share.take() {
            flag.store(true, Ordering::Relaxed);
            if let Some(cb) = &self.on_stream_changed {
                cb(false);
            }
        }
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Stop);
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DesktopVoice {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_ffmpeg_screen_capture() -> Result<Child, String> {
    let mut cmd = crate::platform::no_window_cmd("ffmpeg");
    cmd.args(["-loglevel", "error"]);
    #[cfg(target_os = "windows")]
    {
        cmd.args(["-f", "gdigrab", "-framerate", "30", "-i", "desktop"]);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0.0".into());
        cmd.args(["-f", "x11grab", "-framerate", "30", "-i", &display]);
    }
    cmd.args([
        "-vf",
        "scale='min(1280,iw)':-2,format=yuv420p",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-tune",
        "zerolatency",
        "-profile:v",
        "baseline",
        "-level",
        "3.1",
        "-g",
        "60",
        "-keyint_min",
        "60",
        "-sc_threshold",
        "0",
        "-b:v",
        "2200k",
        "-maxrate",
        "2800k",
        "-bufsize",
        "1200k",
        "-x264-params",
        "repeat-headers=1:annexb=1",
        "-f",
        "h264",
        "pipe:1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    cmd.spawn()
        .map_err(|_| "Screen share requires ffmpeg on PATH".to_owned())
}

fn drain_annex_b_aus(raw: &mut Vec<u8>, au: &mut Vec<u8>, cmd_tx: &mpsc::Sender<Cmd>) {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 3 < raw.len() {
        if raw[i] == 0 && raw[i + 1] == 0 {
            if raw[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            } else if i + 3 < raw.len() && raw[i + 2] == 0 && raw[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    if starts.len() < 2 {
        return;
    }
    let last_start = starts.last().unwrap().0;
    for w in starts.windows(2) {
        let (s, sc_len) = w[0];
        let e = w[1].0;
        let nal = &raw[s..e];
        if nal.len() <= sc_len {
            continue;
        }
        let nal_type = nal[sc_len] & 0x1f;
        let is_vcl = nal_type == 1 || nal_type == 5;
        if is_vcl {
            au.extend_from_slice(nal);
            let _ = cmd_tx.send(Cmd::VideoAccessUnit(std::mem::take(au)));
        } else if nal_type == 7 || nal_type == 8 {
            au.extend_from_slice(nal);
        }
    }
    raw.drain(..last_start);
}

#[allow(clippy::too_many_arguments)]
fn run_voice_loop(
    self_device_id: String,
    ice_servers: Vec<IceServer>,
    cmd_rx: mpsc::Receiver<Cmd>,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
    on_signal: SignalCb,
    on_speaking: SpeakingCb,
    on_video_frame: VideoFrameCb,
) {
    let local_ip = UdpSocket::bind("0.0.0.0:0")
        .and_then(|probe| {
            probe.connect("1.1.1.1:80")?;
            probe.local_addr().map(|a| a.ip())
        })
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let socket = match UdpSocket::bind("0.0.0.0:0")
        .or_else(|_| UdpSocket::bind(SocketAddr::new(local_ip, 0)))
    {
        Ok(s) => s,
        Err(err) => {
            log::warn!("voice UDP bind failed: {err}");
            return;
        }
    };
    let bound_addr = match socket.local_addr() {
        Ok(a) => a,
        Err(_) => return,
    };
    let local_addr = SocketAddr::new(local_ip, bound_addr.port());

    // Quick RFC 5389 STUN Binding Request on the same UDP socket to discover public NAT address.
    let mut srflx_addr: Option<SocketAddr> = None;
    let mut stun_list: Vec<String> = ice_servers
        .iter()
        .flat_map(|s| s.urls.iter())
        .filter_map(|u| u.strip_prefix("stun:"))
        .map(|s| s.split('?').next().unwrap_or(s).to_owned())
        .collect();
    if stun_list.is_empty() {
        stun_list.push("stun.l.google.com:19302".into());
    }
    let _ = socket.set_read_timeout(Some(Duration::from_millis(300)));
    'stun: for target in &stun_list {
        let Ok(addrs) = target.to_socket_addrs() else {
            continue;
        };
        let Some(stun_addr) = addrs.into_iter().find(SocketAddr::is_ipv4) else {
            continue;
        };
        for attempt in 0..2u8 {
            let mut req = [0u8; 20];
            req[0..2].copy_from_slice(&0x0001u16.to_be_bytes());
            req[4..8].copy_from_slice(&0x2112A442u32.to_be_bytes());
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0x1234_5678_9abc_def0)
                .wrapping_add(attempt as u128)
                .to_le_bytes();
            req[8..20].copy_from_slice(&ts[..12]);
            if socket.send_to(&req, stun_addr).is_err() {
                continue;
            }
            let mut resp = [0u8; 256];
            if let Ok((n, _)) = socket.recv_from(&mut resp) {
                if n >= 20 && resp[0] == 0x01 && resp[1] == 0x01 && resp[8..20] == req[8..20] {
                    let mut pos = 20usize;
                    while pos + 4 <= n {
                        let attr_type = u16::from_be_bytes([resp[pos], resp[pos + 1]]);
                        let attr_len = u16::from_be_bytes([resp[pos + 2], resp[pos + 3]]) as usize;
                        pos += 4;
                        if pos + attr_len > n {
                            break;
                        }
                        if attr_type == 0x0020 && attr_len >= 8 && resp[pos + 1] == 0x01 {
                            let port = u16::from_be_bytes([resp[pos + 2], resp[pos + 3]]) ^ 0x2112;
                            let ip = Ipv4Addr::new(
                                resp[pos + 4] ^ 0x21,
                                resp[pos + 5] ^ 0x12,
                                resp[pos + 6] ^ 0xA4,
                                resp[pos + 7] ^ 0x42,
                            );
                            srflx_addr = Some(SocketAddr::new(IpAddr::V4(ip), port));
                            break 'stun;
                        }
                        if attr_type == 0x0001 && attr_len >= 8 && resp[pos + 1] == 0x01 {
                            let port = u16::from_be_bytes([resp[pos + 2], resp[pos + 3]]);
                            let ip = Ipv4Addr::new(resp[pos + 4], resp[pos + 5], resp[pos + 6], resp[pos + 7]);
                            srflx_addr = Some(SocketAddr::new(IpAddr::V4(ip), port));
                            break 'stun;
                        }
                        pos += (attr_len + 3) & !3;
                    }
                }
            }
        }
    }
    log::info!("[voice] UDP local={local_addr} srflx={srflx_addr:?}");
    let _ = socket.set_nonblocking(true);

    let mic_queue: Arc<Mutex<VecDeque<[f32; OPUS_FRAME]>>> = Arc::new(Mutex::new(VecDeque::new()));
    let play_queues: Arc<Mutex<HashMap<String, VecDeque<f32>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let host = cpal::default_host();
    let _in_stream = host.default_input_device().and_then(|dev| {
        let cfg = dev.default_input_config().ok()?;
        let in_rate = cfg.sample_rate().0;
        let in_ch = cfg.channels() as usize;
        let q = mic_queue.clone();
        let mut accum = Vec::<f32>::with_capacity(OPUS_FRAME * 2);
        let mut frac = 0.0f64;
        let step = in_rate as f64 / OPUS_RATE as f64;
        let mut push_mono = move |samples: &[f32]| {
            let mut mono_buf = Vec::with_capacity(samples.len() / in_ch.max(1) + 1);
            for frame in samples.chunks(in_ch.max(1)) {
                let sum: f32 = frame.iter().copied().sum();
                mono_buf.push(sum / frame.len().max(1) as f32);
            }
            if in_rate == OPUS_RATE {
                accum.extend_from_slice(&mono_buf);
            } else {
                let mut idx = frac;
                while (idx as usize) + 1 < mono_buf.len() {
                    let i = idx as usize;
                    let t = (idx - i as f64) as f32;
                    accum.push(mono_buf[i] * (1.0 - t) + mono_buf[i + 1] * t);
                    idx += step;
                }
                frac = (idx - mono_buf.len().saturating_sub(1) as f64).max(0.0);
            }
            while accum.len() >= OPUS_FRAME {
                let mut frame = [0.0f32; OPUS_FRAME];
                frame.copy_from_slice(&accum[..OPUS_FRAME]);
                accum.drain(..OPUS_FRAME);
                if let Ok(mut guard) = q.lock() {
                    if guard.len() > 8 {
                        guard.pop_front();
                    }
                    guard.push_back(frame);
                }
            }
        };
        let scfg: cpal::StreamConfig = cfg.clone().into();
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => dev
                .build_input_stream(&scfg, move |data: &[f32], _| push_mono(data), |_| {}, None)
                .ok()?,
            cpal::SampleFormat::I16 => dev
                .build_input_stream(
                    &scfg,
                    move |data: &[i16], _| {
                        let f: Vec<f32> = data.iter().map(|&v| v as f32 / 32768.0).collect();
                        push_mono(&f);
                    },
                    |_| {},
                    None,
                )
                .ok()?,
            cpal::SampleFormat::U16 => dev
                .build_input_stream(
                    &scfg,
                    move |data: &[u16], _| {
                        let f: Vec<f32> =
                            data.iter().map(|&v| (v as f32 / 32768.0) - 1.0).collect();
                        push_mono(&f);
                    },
                    |_| {},
                    None,
                )
                .ok()?,
            _ => return None,
        };
        stream.play().ok()?;
        Some(stream)
    });

    let _out_stream = host.default_output_device().and_then(|dev| {
        let cfg = dev.default_output_config().ok()?;
        let out_rate = cfg.sample_rate().0;
        let out_ch = cfg.channels() as usize;
        let pq = play_queues.clone();
        let deaf = deafened.clone();
        let step = OPUS_RATE as f64 / out_rate.max(1) as f64;
        let mut phase = 0.0f64;
        let mut cur_sample = 0.0f32;
        let scfg: cpal::StreamConfig = cfg.into();
        let stream = dev
            .build_output_stream(
                &scfg,
                move |out: &mut [f32], _| {
                    if deaf.load(Ordering::Relaxed) {
                        out.fill(0.0);
                        if let Ok(mut map) = pq.lock() {
                            for q in map.values_mut() {
                                q.clear();
                            }
                        }
                        return;
                    }
                    let Ok(mut map) = pq.lock() else {
                        out.fill(0.0);
                        return;
                    };
                    for frame in out.chunks_mut(out_ch.max(1)) {
                        phase += step;
                        while phase >= 1.0 {
                            phase -= 1.0;
                            let mut mixed = 0.0f32;
                            for q in map.values_mut() {
                                if let Some(s) = q.pop_front() {
                                    mixed += s;
                                }
                            }
                            cur_sample = mixed.clamp(-1.0, 1.0);
                        }
                        for s in frame.iter_mut() {
                            *s = cur_sample;
                        }
                    }
                },
                |_| {},
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some(stream)
    });

    let mut encoder = match OpusEncoder::new(OPUS_RATE as i32, 1, Application::Voip) {
        Ok(mut e) => {
            e.bitrate_bps = 48_000;
            Some(e)
        }
        Err(_) => None,
    };

    let mut peers: HashMap<String, Peer> = HashMap::new();
    let mut self_speaking = false;
    let mut self_vad_hold = 0u8;
    let mut udp_buf = [0u8; 4096];
    let mut opus_pkt = [0u8; 1500];
    let mut dec_pcm = [0.0f32; OPUS_FRAME];

    let make_peer = |now: Instant| -> Option<Peer> {
        let mut rtc = RtcConfig::new().build(now);
        if let Ok(c) = Candidate::host(local_addr, "udp") {
            rtc.add_local_candidate(c);
        }
        if let Some(ext) = srflx_addr {
            if let Ok(c) = Candidate::server_reflexive(ext, local_addr, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        let decoder = OpusDecoder::new(OPUS_RATE as i32, 1).ok()?;
        Some(Peer {
            rtc,
            connected: false,
            sdp_established: false,
            audio_mid: None,
            video_mid: None,
            pending_offer: None,
            pending_candidates: Vec::new(),
            decoder,
            video_decoder: None,
            rtp_audio_samples: 0,
            rtp_video_pts: 0,
            speaking: false,
            vad_hold: 0,
        })
    };

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                Cmd::Stop => {
                    if self_speaking {
                        on_speaking(self_device_id.clone(), false);
                    }
                    for (pid, p) in &peers {
                        if p.speaking {
                            on_speaking(pid.clone(), false);
                        }
                    }
                    return;
                }
                Cmd::VideoAccessUnit(au) => {
                    let ts_now = Instant::now();
                    for peer in peers.values_mut() {
                        let Some(mid) = peer.video_mid else {
                            continue;
                        };
                        if let Some(writer) = peer.rtc.writer(mid) {
                            let pt = writer
                                .payload_params()
                                .find(|p| p.spec().codec == Codec::H264)
                                .map(|p| p.pt());
                            if let Some(pt) = pt {
                                let mt = MediaTime::new(peer.rtp_video_pts, Frequency::NINETY_KHZ);
                                let _ = writer.write(pt, ts_now, mt, au.as_slice());
                                peer.rtp_video_pts += 3000; // 30 fps at 90 kHz
                            }
                        }
                    }
                }
                Cmd::SyncPeers(ids) => {
                    let keep: HashSet<String> = ids
                        .into_iter()
                        .filter(|id| !id.is_empty() && id != &self_device_id)
                        .collect();
                    peers.retain(|pid, p| {
                        let ok = keep.contains(pid);
                        if !ok {
                            if p.speaking {
                                on_speaking(pid.clone(), false);
                            }
                            if let Ok(mut pq) = play_queues.lock() {
                                pq.remove(pid);
                            }
                        }
                        ok
                    });
                    let now = Instant::now();
                    for pid in keep {
                        if peers.contains_key(&pid) {
                            continue;
                        }
                        let Some(mut peer) = make_peer(now) else {
                            continue;
                        };
                        if self_device_id < pid {
                            let mut change = peer.rtc.sdp_api();
                            let a_mid = change.add_media(
                                MediaKind::Audio,
                                Direction::SendRecv,
                                None,
                                None,
                                None,
                            );
                            let v_mid = change.add_media(
                                MediaKind::Video,
                                Direction::SendRecv,
                                None,
                                None,
                                None,
                            );
                            if let Some((offer, pending)) = change.apply() {
                                peer.audio_mid = Some(a_mid);
                                peer.video_mid = Some(v_mid);
                                peer.pending_offer = Some(pending);
                                on_signal(
                                    pid.clone(),
                                    RtcSignalPayload::Sdp {
                                        sdp: RtcSessionDesc {
                                            kind: "offer".into(),
                                            sdp: offer.to_sdp_string(),
                                        },
                                    },
                                );
                            }
                        }
                        peers.insert(pid, peer);
                    }
                }
                Cmd::Signal {
                    from_device_id,
                    payload,
                } => {
                    if from_device_id == self_device_id {
                        continue;
                    }
                    let now = Instant::now();
                    if !peers.contains_key(&from_device_id) {
                        if let Some(p) = make_peer(now) {
                            peers.insert(from_device_id.clone(), p);
                        }
                    }
                    let Some(peer) = peers.get_mut(&from_device_id) else {
                        continue;
                    };
                    match payload {
                        RtcSignalPayload::Sdp { sdp } => {
                            if sdp.kind == "offer" {
                                match SdpOffer::from_sdp_string(&sdp.sdp) {
                                    Ok(offer) => match peer.rtc.sdp_api().accept_offer(offer) {
                                        Ok(answer) => {
                                            peer.sdp_established = true;
                                            for c in peer.pending_candidates.drain(..) {
                                                peer.rtc.add_remote_candidate(c);
                                            }
                                            log::info!("[voice] accepted offer from {from_device_id}");
                                            on_signal(
                                                from_device_id.clone(),
                                                RtcSignalPayload::Sdp {
                                                    sdp: RtcSessionDesc {
                                                        kind: "answer".into(),
                                                        sdp: answer.to_sdp_string(),
                                                    },
                                                },
                                            );
                                        }
                                        Err(e) => log::warn!("[voice] accept_offer({from_device_id}) failed: {e}"),
                                    },
                                    Err(e) => log::warn!("[voice] bad offer SDP from {from_device_id}: {e}"),
                                }
                            } else if sdp.kind == "answer" {
                                match (peer.pending_offer.take(), SdpAnswer::from_sdp_string(&sdp.sdp)) {
                                    (Some(pending), Ok(answer)) => {
                                        if let Err(e) = peer.rtc.sdp_api().accept_answer(pending, answer) {
                                            log::warn!("[voice] accept_answer({from_device_id}) failed: {e}");
                                        } else {
                                            peer.sdp_established = true;
                                            for c in peer.pending_candidates.drain(..) {
                                                peer.rtc.add_remote_candidate(c);
                                            }
                                            log::info!("[voice] accepted answer from {from_device_id}");
                                        }
                                    }
                                    (None, _) => log::warn!("[voice] answer from {from_device_id} without pending offer"),
                                    (_, Err(e)) => log::warn!("[voice] bad answer SDP from {from_device_id}: {e}"),
                                }
                            }
                        }
                        RtcSignalPayload::Candidate { candidate } => {
                            if !candidate.candidate.is_empty() {
                                match Candidate::from_sdp_string(&candidate.candidate) {
                                    Ok(c) => {
                                        if peer.sdp_established {
                                            peer.rtc.add_remote_candidate(c);
                                        } else {
                                            peer.pending_candidates.push(c);
                                        }
                                    }
                                    Err(e) => log::debug!("[voice] skip candidate from {from_device_id}: {e}"),
                                }
                            }
                        }
                    }
                }
            }
        }

        let now = Instant::now();
        for _ in 0..256 {
            match socket.recv_from(&mut udp_buf) {
                Ok((n, source)) if n > 0 => {
                    if let Ok(recv) = Receive::new(Protocol::Udp, source, local_addr, &udp_buf[..n])
                    {
                        let input = Input::Receive(now, recv);
                        for peer in peers.values_mut() {
                            if peer.rtc.accepts(&input) {
                                let _ = peer.rtc.handle_input(input);
                                break;
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                // Windows raises WSAECONNRESET on unconnected UDP sockets after ICMP Port Unreachable.
                Err(e) if e.kind() == ErrorKind::ConnectionReset => continue,
                Err(_) => break,
            }
        }

        let is_muted = muted.load(Ordering::Relaxed);
        let mic_frames: Vec<[f32; OPUS_FRAME]> = if let Ok(mut q) = mic_queue.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        };
        for frame in mic_frames {
            let active = if is_muted {
                self_vad_hold = 0;
                false
            } else {
                let rms = (frame.iter().map(|s| s * s).sum::<f32>() / OPUS_FRAME as f32).sqrt();
                if rms > VAD_RMS_THRESHOLD {
                    self_vad_hold = VAD_HOLD_FRAMES;
                    true
                } else if self_vad_hold > 0 {
                    self_vad_hold -= 1;
                    true
                } else {
                    false
                }
            };
            if active != self_speaking {
                self_speaking = active;
                on_speaking(self_device_id.clone(), active);
            }
            if !is_muted && !peers.is_empty() {
                if let Some(enc) = encoder.as_mut() {
                    if let Ok(len) = enc.encode(&frame, OPUS_FRAME, &mut opus_pkt) {
                        let data = &opus_pkt[..len];
                        let ts_now = Instant::now();
                        for peer in peers.values_mut() {
                            if !peer.connected {
                                continue;
                            }
                            let Some(mid) = peer.audio_mid else {
                                continue;
                            };
                            if let Some(writer) = peer.rtc.writer(mid) {
                                let pt = writer
                                    .payload_params()
                                    .find(|p| p.spec().codec == Codec::Opus)
                                    .map(|p| p.pt());
                                if let Some(pt) = pt {
                                    let mt = MediaTime::new(
                                        peer.rtp_audio_samples,
                                        Frequency::FORTY_EIGHT_KHZ,
                                    );
                                    let _ = writer.write(pt, ts_now, mt, data);
                                    peer.rtp_audio_samples += OPUS_FRAME as u64;
                                }
                            }
                        }
                    }
                }
            }
        }

        let now = Instant::now();
        for (pid, peer) in peers.iter_mut() {
            let _ = peer.rtc.handle_input(Input::Timeout(now));
            loop {
                match peer.rtc.poll_output() {
                    Ok(Output::Transmit(tx)) => {
                        let _ = socket.send_to(&tx.contents, tx.destination);
                    }
                    Ok(Output::Event(ev)) => match ev {
                        Event::Connected => {
                            peer.connected = true;
                            log::info!("[voice] peer {pid} WebRTC connected");
                        }
                        Event::IceConnectionStateChange(st) => {
                            log::info!("[voice] peer {pid} ICE state: {st:?}");
                        }
                        Event::MediaAdded(m) if m.kind == MediaKind::Audio => {
                            peer.audio_mid = Some(m.mid);
                        }
                        Event::MediaAdded(m) if m.kind == MediaKind::Video => {
                            peer.video_mid = Some(m.mid);
                        }
                        Event::MediaData(md) if md.params.spec().codec == Codec::Opus => {
                            if let Ok(n) = peer.decoder.decode(&md.data, OPUS_FRAME, &mut dec_pcm) {
                                let samples = &dec_pcm[..n.min(OPUS_FRAME)];
                                let rms = (samples.iter().map(|s| s * s).sum::<f32>()
                                    / samples.len().max(1) as f32)
                                    .sqrt();
                                let active = if rms > VAD_RMS_THRESHOLD {
                                    peer.vad_hold = VAD_HOLD_FRAMES;
                                    true
                                } else if peer.vad_hold > 0 {
                                    peer.vad_hold -= 1;
                                    true
                                } else {
                                    false
                                };
                                if active != peer.speaking {
                                    peer.speaking = active;
                                    on_speaking(pid.clone(), active);
                                }
                                if let Ok(mut map) = play_queues.lock() {
                                    let q = map.entry(pid.clone()).or_default();
                                    if q.len() > OPUS_FRAME * 8 {
                                        q.drain(..OPUS_FRAME * 4);
                                    }
                                    q.extend(samples.iter().copied());
                                }
                            }
                        }
                        Event::MediaData(md) if md.params.spec().codec == Codec::H264 => {
                            if peer.video_decoder.is_none() {
                                peer.video_decoder =
                                    H264DecoderPipe::spawn(pid.clone(), on_video_frame.clone());
                            }
                            if let Some(dec) = peer.video_decoder.as_mut() {
                                dec.write_annex_b(&md.data);
                            }
                        }
                        _ => {}
                    },
                    Ok(Output::Timeout(_)) | Err(_) => break,
                }
            }
        }

        thread::sleep(Duration::from_millis(8));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn str0m_bidirectional_opus_loopback() {
        CRYPTO_INIT.call_once(|| {
            str0m::crypto::from_feature_flags().install_process_default();
        });
        let sock_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sock_b = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock_a.set_nonblocking(true).unwrap();
        sock_b.set_nonblocking(true).unwrap();
        let addr_a = sock_a.local_addr().unwrap();
        let addr_b = sock_b.local_addr().unwrap();

        let now = Instant::now();
        let mut a = RtcConfig::new().build(now);
        let mut b = RtcConfig::new().build(now);
        a.add_local_candidate(Candidate::host(addr_a, "udp").unwrap());
        b.add_local_candidate(Candidate::host(addr_b, "udp").unwrap());

        let mut change = a.sdp_api();
        let a_mid_a = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let _v_mid_a = change.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
        let (offer, pending) = change.apply().unwrap();
        let answer = b.sdp_api().accept_offer(offer).unwrap();
        a.sdp_api().accept_answer(pending, answer).unwrap();

        let mut enc_a = OpusEncoder::new(OPUS_RATE as i32, 1, Application::Voip).unwrap();
        let mut enc_b = OpusEncoder::new(OPUS_RATE as i32, 1, Application::Voip).unwrap();
        let mut dec_a = OpusDecoder::new(OPUS_RATE as i32, 1).unwrap();
        let mut dec_b = OpusDecoder::new(OPUS_RATE as i32, 1).unwrap();
        let mut tone = [0.0f32; OPUS_FRAME];
        for (i, s) in tone.iter_mut().enumerate() {
            *s = (i as f32 * 440.0 * std::f32::consts::TAU / OPUS_RATE as f32).sin() * 0.4;
        }
        let mut pkt = [0u8; 1500];
        let mut dec_buf = [0.0f32; OPUS_FRAME];
        let mut udp_buf = [0u8; 4096];

        let mut a_mid_b: Option<Mid> = None;
        let mut a_connected = false;
        let mut b_connected = false;
        let mut a_got_audio = 0usize;
        let mut b_got_audio = 0usize;
        let mut pts_a = 0u64;
        let mut pts_b = 0u64;

        for step in 0..200 {
            let now = Instant::now();
            while let Ok((n, src)) = sock_a.recv_from(&mut udp_buf) {
                if let Ok(r) = Receive::new(Protocol::Udp, src, addr_a, &udp_buf[..n]) {
                    let inp = Input::Receive(now, r);
                    if a.accepts(&inp) {
                        a.handle_input(inp).unwrap();
                    }
                }
            }
            while let Ok((n, src)) = sock_b.recv_from(&mut udp_buf) {
                if let Ok(r) = Receive::new(Protocol::Udp, src, addr_b, &udp_buf[..n]) {
                    let inp = Input::Receive(now, r);
                    if b.accepts(&inp) {
                        b.handle_input(inp).unwrap();
                    }
                }
            }

            if step % 2 == 0 {
                let len_a = enc_a.encode(&tone, OPUS_FRAME, &mut pkt).unwrap();
                if let Some(w) = a.writer(a_mid_a) {
                    let pt = w.payload_params().find(|p| p.spec().codec == Codec::Opus).map(|p| p.pt());
                    if let Some(pt) = pt {
                        let _ = w.write(pt, now, MediaTime::new(pts_a, Frequency::FORTY_EIGHT_KHZ), &pkt[..len_a]);
                        pts_a += OPUS_FRAME as u64;
                    }
                }
                if let Some(mid_b) = a_mid_b {
                    let len_b = enc_b.encode(&tone, OPUS_FRAME, &mut pkt).unwrap();
                    if let Some(w) = b.writer(mid_b) {
                        let pt = w.payload_params().find(|p| p.spec().codec == Codec::Opus).map(|p| p.pt());
                        if let Some(pt) = pt {
                            let _ = w.write(pt, now, MediaTime::new(pts_b, Frequency::FORTY_EIGHT_KHZ), &pkt[..len_b]);
                            pts_b += OPUS_FRAME as u64;
                        }
                    }
                }
            }

            let _ = a.handle_input(Input::Timeout(now));
            while let Ok(out) = a.poll_output() {
                match out {
                    Output::Transmit(tx) => { let _ = sock_a.send_to(&tx.contents, tx.destination); }
                    Output::Event(Event::Connected) => a_connected = true,
                    Output::Event(Event::MediaData(md)) if md.params.spec().codec == Codec::Opus => {
                        let n = dec_a.decode(&md.data, OPUS_FRAME, &mut dec_buf).unwrap();
                        if n > 0 { a_got_audio += 1; }
                    }
                    Output::Timeout(_) => break,
                    _ => {}
                }
            }

            let _ = b.handle_input(Input::Timeout(now));
            while let Ok(out) = b.poll_output() {
                match out {
                    Output::Transmit(tx) => { let _ = sock_b.send_to(&tx.contents, tx.destination); }
                    Output::Event(Event::Connected) => b_connected = true,
                    Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Audio => a_mid_b = Some(m.mid),
                    Output::Event(Event::MediaData(md)) if md.params.spec().codec == Codec::Opus => {
                        let n = dec_b.decode(&md.data, OPUS_FRAME, &mut dec_buf).unwrap();
                        if n > 0 { b_got_audio += 1; }
                    }
                    Output::Timeout(_) => break,
                    _ => {}
                }
            }

            if a_got_audio >= 3 && b_got_audio >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(a_connected && b_connected, "connected: a={a_connected} b={b_connected}");
        assert!(a_got_audio >= 3 && b_got_audio >= 3, "audio: a={a_got_audio} b={b_got_audio} mid_b={a_mid_b:?}");
    }
}
