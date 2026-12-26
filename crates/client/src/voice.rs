use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket},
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

enum Cmd {
    SyncPeers(Vec<String>),
    Signal {
        from_device_id: String,
        payload: RtcSignalPayload,
    },
    Stop,
}

struct Peer {
    rtc: Rtc,
    audio_mid: Option<Mid>,
    pending_offer: Option<SdpPendingOffer>,
    decoder: OpusDecoder,
    rtp_samples: u64,
    speaking: bool,
    vad_hold: u8,
}

pub struct DesktopVoice {
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
}

impl Default for DesktopVoice {
    fn default() -> Self {
        Self {
            cmd_tx: None,
            thread: None,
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
    ) {
        self.stop();
        CRYPTO_INIT.call_once(|| {
            str0m::crypto::from_feature_flags().install_process_default();
        });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let _ = cmd_tx.send(Cmd::SyncPeers(initial_peers));
        let muted = self.muted.clone();
        let deafened = self.deafened.clone();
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

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, deafened: bool) {
        self.deafened.store(deafened, Ordering::Relaxed);
    }

    pub fn stop(&mut self) {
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

fn run_voice_loop(
    self_device_id: String,
    ice_servers: Vec<IceServer>,
    cmd_rx: mpsc::Receiver<Cmd>,
    muted: Arc<AtomicBool>,
    deafened: Arc<AtomicBool>,
    on_signal: SignalCb,
    on_speaking: SpeakingCb,
) {
    // 1. Discover outbound local IPv4 without sending packets, then bind UDP socket.
    let local_ip = UdpSocket::bind("0.0.0.0:0")
        .and_then(|probe| {
            probe.connect("1.1.1.1:80")?;
            probe.local_addr().map(|a| a.ip())
        })
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let socket = match UdpSocket::bind(SocketAddr::new(local_ip, 0))
        .or_else(|_| UdpSocket::bind("0.0.0.0:0"))
    {
        Ok(s) => s,
        Err(err) => {
            log::warn!("voice UDP bind failed: {err}");
            return;
        }
    };
    let local_addr = match socket.local_addr() {
        Ok(a) => a,
        Err(_) => return,
    };

    // 2. Quick RFC 5389 STUN Binding Request on the same UDP socket to discover public NAT address.
    let mut srflx_addr: Option<SocketAddr> = None;
    let stun_targets: Vec<String> = ice_servers
        .iter()
        .flat_map(|s| s.urls.iter())
        .filter_map(|u| u.strip_prefix("stun:"))
        .map(|s| s.split('?').next().unwrap_or(s).to_owned())
        .collect();
    let mut stun_list = stun_targets;
    if stun_list.is_empty() {
        stun_list.push("stun.l.google.com:19302".into());
    }
    let _ = socket.set_read_timeout(Some(Duration::from_millis(350)));
    'stun: for target in &stun_list {
        let Ok(addrs) = target.to_socket_addrs() else {
            continue;
        };
        let Some(stun_addr) = addrs.into_iter().find(SocketAddr::is_ipv4) else {
            continue;
        };
        let mut req = [0u8; 20];
        req[0..2].copy_from_slice(&0x0001u16.to_be_bytes()); // Binding Request
        req[4..8].copy_from_slice(&0x2112A442u32.to_be_bytes()); // Magic cookie
        let ts = Instant::now().elapsed().as_nanos().to_le_bytes();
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
                    // XOR-MAPPED-ADDRESS (0x0020) IPv4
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
                    pos += (attr_len + 3) & !3;
                }
            }
        }
    }
    let _ = socket.set_nonblocking(true);

    // 3. Open default microphone (48 kHz mono frames) + speaker playback mixer via cpal.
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
            audio_mid: None,
            pending_offer: None,
            decoder,
            rtp_samples: 0,
            speaking: false,
            vad_hold: 0,
        })
    };

    loop {
        // A. Drain control commands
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
                            let mid = change.add_media(
                                MediaKind::Audio,
                                Direction::SendRecv,
                                None,
                                None,
                                None,
                            );
                            if let Some((offer, pending)) = change.apply() {
                                peer.audio_mid = Some(mid);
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
                                if let Ok(offer) = SdpOffer::from_sdp_string(&sdp.sdp) {
                                    if let Ok(answer) = peer.rtc.sdp_api().accept_offer(offer) {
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
                                }
                            } else if sdp.kind == "answer" {
                                if let (Some(pending), Ok(answer)) = (
                                    peer.pending_offer.take(),
                                    SdpAnswer::from_sdp_string(&sdp.sdp),
                                ) {
                                    let _ = peer.rtc.sdp_api().accept_answer(pending, answer);
                                }
                            }
                        }
                        RtcSignalPayload::Candidate { candidate } => {
                            if !candidate.candidate.is_empty() {
                                if let Ok(c) = Candidate::from_sdp_string(&candidate.candidate) {
                                    peer.rtc.add_remote_candidate(c);
                                }
                            }
                        }
                    }
                }
            }
        }

        // B. Drain incoming UDP packets into matching str0m peer
        let now = Instant::now();
        loop {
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
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                _ => break,
            }
        }

        // C. Drain mic frames: run local VAD and encode+send Opus RTP to all connected peers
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
                            let Some(mid) = peer.audio_mid else {
                                continue;
                            };
                            if let Some(writer) = peer.rtc.writer(mid) {
                                let pt = writer
                                    .payload_params()
                                    .find(|p| p.spec().codec == Codec::Opus)
                                    .map(|p| p.pt());
                                if let Some(pt) = pt {
                                    let mt =
                                        MediaTime::new(peer.rtp_samples, Frequency::FORTY_EIGHT_KHZ);
                                    let _ = writer.write(pt, ts_now, mt, data);
                                    peer.rtp_samples += OPUS_FRAME as u64;
                                }
                            }
                        }
                    }
                }
            }
        }

        // D. Poll str0m outputs (transmit UDP + decode incoming Opus audio + remote VAD)
        let now = Instant::now();
        for (pid, peer) in peers.iter_mut() {
            let _ = peer.rtc.handle_input(Input::Timeout(now));
            loop {
                match peer.rtc.poll_output() {
                    Ok(Output::Transmit(tx)) => {
                        let _ = socket.send_to(&tx.contents, tx.destination);
                    }
                    Ok(Output::Event(ev)) => match ev {
                        Event::MediaAdded(m) if m.kind == MediaKind::Audio => {
                            peer.audio_mid = Some(m.mid);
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
                        _ => {}
                    },
                    Ok(Output::Timeout(_)) | Err(_) => break,
                }
            }
        }

        thread::sleep(Duration::from_millis(8));
    }
}
