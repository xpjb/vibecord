use chad::Waker;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::{
    collections::VecDeque,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub struct YuvFrame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
}

struct Shared {
    stop: AtomicBool,
    paused: AtomicBool,
    muted: AtomicBool,
    looping: AtomicBool,
    ended: AtomicBool,
    volume_bits: AtomicU32,
    pos_ms: AtomicU32,
    latest_frame: Mutex<Option<YuvFrame>>,
    audio_ring: Mutex<VecDeque<f32>>,
    children: Mutex<Vec<Child>>,
}

struct AudioOutput {
    _stream: cpal::Stream,
    sample_rate: u32,
    channels: u16,
}

pub struct DesktopVideoPlayer {
    path: PathBuf,
    ffmpeg_bin: PathBuf,
    out_w: u32,
    out_h: u32,
    fps: f32,
    duration: f32,
    has_audio: bool,
    speed: f32,
    waker: Waker,
    shared: Arc<Shared>,
    audio: Option<AudioOutput>,
    threads: Vec<JoinHandle<()>>,
}

impl DesktopVideoPlayer {
    pub fn open(id: &str, filename: &str, bytes: &[u8], waker: Waker) -> Result<Self, String> {
        let ffmpeg_bin = find_tool("ffmpeg").ok_or_else(|| "ffmpeg not found on PATH".to_owned())?;
        let ffprobe_bin = find_tool("ffprobe").ok_or_else(|| "ffprobe not found on PATH".to_owned())?;

        let dir = std::env::temp_dir().join("vibecord-media");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let ext = filename
            .rsplit('.')
            .next()
            .filter(|e| e.len() <= 6 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("mp4");
        let path = dir.join(format!("play_{id}.{ext}"));
        if !path.exists() {
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        }

        let probe_out = crate::platform::no_window_cmd(&ffprobe_bin)
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(&path)
            .output()
            .map_err(|e| format!("ffprobe failed: {e}"))?;
        if !probe_out.status.success() {
            return Err("ffprobe could not inspect video".into());
        }
        let info: serde_json::Value =
            serde_json::from_slice(&probe_out.stdout).map_err(|e| e.to_string())?;

        let streams = info["streams"]
            .as_array()
            .ok_or_else(|| "no media streams found".to_owned())?;
        let vstream = streams
            .iter()
            .find(|s| s["codec_type"].as_str() == Some("video"))
            .ok_or_else(|| "no video stream found".to_owned())?;
        let has_audio = streams
            .iter()
            .any(|s| s["codec_type"].as_str() == Some("audio"));

        let src_w = vstream["width"].as_u64().unwrap_or(0) as u32;
        let src_h = vstream["height"].as_u64().unwrap_or(0) as u32;
        if src_w < 2 || src_h < 2 {
            return Err("invalid video dimensions".into());
        }
        let scale = if src_w > 1920 { 1920.0 / src_w as f32 } else { 1.0 };
        let out_w = (((src_w as f32 * scale).round() as u32) & !1).max(2);
        let out_h = (((src_h as f32 * scale).round() as u32) & !1).max(2);

        let parse_rate = |key: &str| -> Option<f32> {
            let raw = vstream[key].as_str()?;
            let (n, d) = raw.split_once('/')?;
            let num: f32 = n.parse().ok()?;
            let den: f32 = d.parse().ok()?;
            (den > 0.0 && num > 0.0).then_some(num / den)
        };
        let fps = parse_rate("avg_frame_rate")
            .or_else(|| parse_rate("r_frame_rate"))
            .filter(|f| f.is_finite() && *f >= 1.0 && *f <= 120.0)
            .unwrap_or(30.0);

        let duration = info["format"]["duration"]
            .as_str()
            .and_then(|s| s.parse::<f32>().ok())
            .or_else(|| vstream["duration"].as_str().and_then(|s| s.parse::<f32>().ok()))
            .filter(|d| d.is_finite() && *d >= 0.0)
            .unwrap_or(0.0);

        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            looping: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            pos_ms: AtomicU32::new(0),
            latest_frame: Mutex::new(None),
            audio_ring: Mutex::new(VecDeque::with_capacity(48_000 * 2)),
            children: Mutex::new(Vec::new()),
        });

        let audio = if has_audio {
            open_audio_output(shared.clone())
        } else {
            None
        };

        let mut player = Self {
            path,
            ffmpeg_bin,
            out_w,
            out_h,
            fps,
            duration,
            has_audio,
            speed: 1.0,
            waker,
            shared,
            audio,
            threads: Vec::new(),
        };
        player.start_from(0.0);
        Ok(player)
    }

    pub fn take_frame(&mut self) -> Option<YuvFrame> {
        let frame = self.shared.latest_frame.lock().unwrap().take();
        if self.shared.ended.load(Ordering::Relaxed)
            && self.shared.looping.load(Ordering::Relaxed)
            && !self.shared.paused.load(Ordering::Relaxed)
        {
            self.start_from(0.0);
        }
        frame
    }

    pub fn toggle_pause(&mut self) {
        if self.shared.ended.load(Ordering::Relaxed) {
            self.shared.paused.store(false, Ordering::Relaxed);
            self.start_from(0.0);
            return;
        }
        let next = !self.shared.paused.load(Ordering::Relaxed);
        self.shared.paused.store(next, Ordering::Relaxed);
    }

    pub fn toggle_mute(&mut self) {
        let next = !self.shared.muted.load(Ordering::Relaxed);
        self.shared.muted.store(next, Ordering::Relaxed);
    }

    pub fn adjust_volume(&mut self, delta: f32) {
        let cur = self.volume();
        let next = (cur + delta).clamp(0.0, 1.0);
        self.shared
            .volume_bits
            .store(next.to_bits(), Ordering::Relaxed);
        if next > 0.01 {
            self.shared.muted.store(false, Ordering::Relaxed);
        }
    }

    pub fn toggle_loop(&mut self) {
        let next = !self.shared.looping.load(Ordering::Relaxed);
        self.shared.looping.store(next, Ordering::Relaxed);
    }

    pub fn cycle_speed(&mut self) {
        const SPEEDS: [f32; 5] = [0.5, 1.0, 1.25, 1.5, 2.0];
        let idx = SPEEDS
            .iter()
            .position(|&s| (s - self.speed).abs() < 0.05)
            .unwrap_or(1);
        self.speed = SPEEDS[(idx + 1) % SPEEDS.len()];
        let pos = self.position_secs();
        self.start_from(pos);
    }

    pub fn seek(&mut self, secs: f32) {
        let clamped = if self.duration > 0.0 {
            secs.clamp(0.0, (self.duration - 0.05).max(0.0))
        } else {
            secs.max(0.0)
        };
        self.start_from(clamped);
    }

    pub fn seek_by(&mut self, delta: f32) {
        self.seek(self.position_secs() + delta);
    }

    pub fn position_secs(&self) -> f32 {
        self.shared.pos_ms.load(Ordering::Relaxed) as f32 / 1000.0
    }

    pub fn duration_secs(&self) -> f32 {
        self.duration
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed) || self.shared.ended.load(Ordering::Relaxed)
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed) || self.volume() < 0.01
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume_bits.load(Ordering::Relaxed))
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn looping(&self) -> bool {
        self.shared.looping.load(Ordering::Relaxed)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.out_w, self.out_h)
    }

    fn stop_workers(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Ok(mut list) = self.shared.children.lock() {
            for child in list.iter_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            list.clear();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
        if let Ok(mut ring) = self.shared.audio_ring.lock() {
            ring.clear();
        }
    }

    fn start_from(&mut self, start_secs: f32) {
        self.stop_workers();
        self.shared.stop.store(false, Ordering::Relaxed);
        self.shared.ended.store(false, Ordering::Relaxed);
        self.shared
            .pos_ms
            .store((start_secs * 1000.0) as u32, Ordering::Relaxed);

        let w = self.out_w;
        let h = self.out_h;
        let fps = self.fps;
        let speed = self.speed;
        let ss = format!("{start_secs:.3}");

        // Video pipe -> raw YUV420p frames
        if let Ok(mut vchild) = crate::platform::no_window_cmd(&self.ffmpeg_bin)
            .args(["-v", "error", "-ss", &ss, "-i"])
            .arg(&self.path)
            .args([
                "-an",
                "-sn",
                "-vf",
                &format!("scale={w}:{h},format=yuv420p"),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdout) = vchild.stdout.take() {
                self.shared.children.lock().unwrap().push(vchild);
                let shared = self.shared.clone();
                let waker = self.waker.clone();
                let y_len = (w as usize) * (h as usize);
                let c_len = ((w / 2) as usize) * ((h / 2) as usize);
                let frame_len = y_len + c_len * 2;
                let frame_step = Duration::from_secs_f64(1.0 / (fps as f64 * speed as f64));
                self.threads.push(thread::spawn(move || {
                    let mut buf = vec![0u8; frame_len];
                    let mut frame_idx: u64 = 0;
                    let mut clock = Instant::now();
                    let mut showed_first = false;
                    while !shared.stop.load(Ordering::Relaxed) {
                        if showed_first && shared.paused.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(16));
                            clock = Instant::now();
                            continue;
                        }
                        if stdout.read_exact(&mut buf).is_err() {
                            if !shared.stop.load(Ordering::Relaxed) {
                                shared.ended.store(true, Ordering::Relaxed);
                                waker.wake();
                            }
                            break;
                        }
                        let y = buf[..y_len].to_vec();
                        let u = buf[y_len..y_len + c_len].to_vec();
                        let v = buf[y_len + c_len..].to_vec();
                        *shared.latest_frame.lock().unwrap() = Some(YuvFrame {
                            width: w,
                            height: h,
                            y,
                            u,
                            v,
                        });
                        let cur_ms = ((start_secs as f64 + frame_idx as f64 / fps as f64) * 1000.0) as u32;
                        shared.pos_ms.store(cur_ms, Ordering::Relaxed);
                        waker.wake();
                        frame_idx += 1;
                        showed_first = true;
                        clock += frame_step;
                        let now = Instant::now();
                        if clock > now {
                            let sleep_dur = clock.duration_since(now).min(Duration::from_millis(100));
                            thread::sleep(sleep_dur);
                        } else if now.duration_since(clock) > Duration::from_millis(200) {
                            clock = now;
                        }
                    }
                }));
            } else {
                let _ = vchild.kill();
            }
        }

        // Audio pipe -> f32le PCM into cpal ring buffer
        if self.has_audio
            && let Some(ref audio) = self.audio
        {
            let sr = audio.sample_rate;
            let ch = audio.channels.max(1);
            let atempo = format!("atempo={speed:.2}");
            if let Ok(mut achild) = crate::platform::no_window_cmd(&self.ffmpeg_bin)
                .args(["-v", "error", "-ss", &ss, "-i"])
                .arg(&self.path)
                .args([
                    "-vn",
                    "-sn",
                    "-af",
                    &atempo,
                    "-f",
                    "f32le",
                    "-ac",
                    &ch.to_string(),
                    "-ar",
                    &sr.to_string(),
                    "pipe:1",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdout) = achild.stdout.take() {
                    self.shared.children.lock().unwrap().push(achild);
                    let shared = self.shared.clone();
                    let max_samples = (sr as usize) * (ch as usize) / 2;
                    self.threads.push(thread::spawn(move || {
                        let mut raw = [0u8; 4096];
                        while !shared.stop.load(Ordering::Relaxed) {
                            let ring_len = shared.audio_ring.lock().unwrap().len();
                            if ring_len >= max_samples {
                                thread::sleep(Duration::from_millis(12));
                                continue;
                            }
                            let Ok(n) = stdout.read(&mut raw) else { break };
                            if n == 0 {
                                break;
                            }
                            let usable = n & !3;
                            if usable == 0 {
                                continue;
                            }
                            let mut ring = shared.audio_ring.lock().unwrap();
                            for chunk in raw[..usable].chunks_exact(4) {
                                ring.push_back(f32::from_le_bytes([
                                    chunk[0], chunk[1], chunk[2], chunk[3],
                                ]));
                            }
                        }
                    }));
                } else {
                    let _ = achild.kill();
                }
            }
        }
    }
}

impl Drop for DesktopVideoPlayer {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

fn find_tool(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    if let Ok(cur_exe) = std::env::current_exe()
        && let Some(dir) = cur_exe.parent()
    {
        let local = dir.join(&exe_name);
        if local.is_file() {
            return Some(local);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join(&exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let fallback = Path::new("/usr/bin").join(&exe_name);
    fallback.is_file().then_some(fallback)
}

fn open_audio_output(shared: Arc<Shared>) -> Option<AudioOutput> {
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let config = device.default_output_config().ok()?;
    let sample_rate = config.sample_rate().0;
    let channels = config.channels();
    let stream_cfg: cpal::StreamConfig = config.clone().into();
    let err_fn = |err| log::warn!("video audio stream error: {err}");
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device
            .build_output_stream(
                &stream_cfg,
                move |out: &mut [f32], _| {
                    let paused = shared.paused.load(Ordering::Relaxed);
                    let muted = shared.muted.load(Ordering::Relaxed);
                    let vol = if muted {
                        0.0
                    } else {
                        f32::from_bits(shared.volume_bits.load(Ordering::Relaxed))
                    };
                    if paused {
                        out.fill(0.0);
                        return;
                    }
                    let mut ring = shared.audio_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        *s = ring.pop_front().unwrap_or(0.0) * vol;
                    }
                },
                err_fn,
                None,
            )
            .ok()?,
        cpal::SampleFormat::I16 => device
            .build_output_stream(
                &stream_cfg,
                move |out: &mut [i16], _| {
                    let paused = shared.paused.load(Ordering::Relaxed);
                    let muted = shared.muted.load(Ordering::Relaxed);
                    let vol = if muted {
                        0.0
                    } else {
                        f32::from_bits(shared.volume_bits.load(Ordering::Relaxed))
                    };
                    if paused {
                        out.fill(0);
                        return;
                    }
                    let mut ring = shared.audio_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        let v = (ring.pop_front().unwrap_or(0.0) * vol).clamp(-1.0, 1.0);
                        *s = (v * i16::MAX as f32) as i16;
                    }
                },
                err_fn,
                None,
            )
            .ok()?,
        cpal::SampleFormat::U16 => device
            .build_output_stream(
                &stream_cfg,
                move |out: &mut [u16], _| {
                    let paused = shared.paused.load(Ordering::Relaxed);
                    let muted = shared.muted.load(Ordering::Relaxed);
                    let vol = if muted {
                        0.0
                    } else {
                        f32::from_bits(shared.volume_bits.load(Ordering::Relaxed))
                    };
                    if paused {
                        out.fill(u16::MAX / 2);
                        return;
                    }
                    let mut ring = shared.audio_ring.lock().unwrap();
                    for s in out.iter_mut() {
                        let v = (ring.pop_front().unwrap_or(0.0) * vol).clamp(-1.0, 1.0);
                        *s = ((v * 0.5 + 0.5) * u16::MAX as f32) as u16;
                    }
                },
                err_fn,
                None,
            )
            .ok()?,
        _ => return None,
    };
    stream.play().ok()?;
    Some(AudioOutput {
        _stream: stream,
        sample_rate,
        channels,
    })
}
