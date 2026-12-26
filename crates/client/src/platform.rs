#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VoiceCue {
    Join,
    Leave,
    PeerJoin,
    PeerLeave,
    Mute,
    Unmute,
    Deafen,
    Undeafen,
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use vibecord_proto::{IceServer, RtcSignalPayload};

    pub(crate) fn no_window_cmd(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
        #[allow(unused_mut)]
        let mut cmd = std::process::Command::new(program);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    pub fn open_url(url: &str) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        #[cfg(target_os = "windows")]
        let _ = no_window_cmd("cmd")
            .args(["/C", "start", "", url])
            .spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(url).spawn();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }

    pub fn save_file(filename: &str, _mime: &str, bytes: &[u8]) -> Result<String, String> {
        #[cfg(not(target_os = "android"))]
        {
            if let Some(path) = rfd::FileDialog::new().set_file_name(filename).save_file() {
                std::fs::write(&path, bytes).map_err(|e| format!("Save failed: {e}"))?;
                return Ok(format!("Saved {}", path.display()));
            }
            return Ok(String::new());
        }
        #[cfg(target_os = "android")]
        {
            let _ = (filename, bytes);
            Err("Direct file save is not available on Android yet".into())
        }
    }

    pub fn open_temp_file(id: &str, filename: &str, _mime: &str, bytes: &[u8]) -> Result<(), String> {
        let dir = std::env::temp_dir().join("vibecord-media");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let clean: String = filename
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .take(80)
            .collect();
        let name = if clean.is_empty() {
            format!("{id}.bin")
        } else {
            format!("{}_{}", &id[..id.len().min(8)], clean)
        };
        let path = dir.join(name);
        if !path.exists() {
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        }
        #[cfg(target_os = "windows")]
        let _ = no_window_cmd("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(&path).spawn();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        Ok(())
    }

    pub fn extract_video_poster(
        id: String,
        filename: String,
        _mime: String,
        bytes: Vec<u8>,
        on_ready: impl Fn(String, u32, u32, Vec<u8>, f32) + Send + 'static,
    ) {
        #[cfg(not(target_os = "android"))]
        std::thread::spawn(move || {
            let dir = std::env::temp_dir().join("vibecord-media");
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            let ext = filename
                .rsplit('.')
                .next()
                .filter(|e| e.len() <= 6 && e.chars().all(|c| c.is_ascii_alphanumeric()))
                .unwrap_or("mp4");
            let path = dir.join(format!("poster_{id}.{ext}"));
            if !path.exists() && std::fs::write(&path, &bytes).is_err() {
                return;
            }
            let duration = no_window_cmd("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-show_entries",
                    "format=duration",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(&path)
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|s| s.trim().parse::<f32>().ok())
                .filter(|d| d.is_finite() && *d >= 0.0)
                .unwrap_or(0.0);
            let out = no_window_cmd("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-ss",
                    "00:00:00.100",
                    "-i",
                ])
                .arg(&path)
                .args([
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale='min(640,iw)':-2",
                    "-f",
                    "image2pipe",
                    "-vcodec",
                    "png",
                    "pipe:1",
                ])
                .output();
            let png = match out {
                Ok(o) if o.status.success() && !o.stdout.is_empty() => o.stdout,
                _ => match no_window_cmd("ffmpeg")
                    .args(["-v", "error", "-i"])
                    .arg(&path)
                    .args([
                        "-frames:v",
                        "1",
                        "-vf",
                        "scale='min(640,iw)':-2",
                        "-f",
                        "image2pipe",
                        "-vcodec",
                        "png",
                        "pipe:1",
                    ])
                    .output()
                {
                    Ok(o) if o.status.success() && !o.stdout.is_empty() => o.stdout,
                    _ => return,
                },
            };
            if let Ok(img) = image::load_from_memory(&png) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                if w > 0 && h > 0 {
                    on_ready(id, w, h, rgba.into_raw(), duration);
                }
            }
        });
        #[cfg(target_os = "android")]
        {
            let _ = (id, filename, bytes, on_ready);
        }
    }

    pub fn read_clipboard_png() -> Option<Vec<u8>> {
        #[cfg(not(target_os = "android"))]
        {
            if let Ok(mut cb) = arboard::Clipboard::new()
                && let Ok(img) = cb.get_image()
                && let Some(buf) = image::RgbaImage::from_raw(
                    img.width as u32,
                    img.height as u32,
                    img.bytes.into_owned(),
                )
            {
                let mut png = Vec::new();
                if image::DynamicImage::ImageRgba8(buf)
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .is_ok()
                {
                    return Some(png);
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let try_img = |prog: &str, args: &[&str]| -> Option<Vec<u8>> {
                    let out = std::process::Command::new(prog).args(args).output().ok()?;
                    (out.status.success() && out.stdout.len() > 8).then_some(out.stdout)
                };
                if std::env::var_os("WAYLAND_DISPLAY").is_some()
                    && let Some(bytes) = try_img("wl-paste", &["--type", "image/png"])
                {
                    return Some(bytes);
                }
                if let Some(bytes) =
                    try_img("xclip", &["-o", "-selection", "clipboard", "-t", "image/png"])
                {
                    return Some(bytes);
                }
            }
            None
        }
        #[cfg(target_os = "android")]
        {
            None
        }
    }

    pub fn play_voice_cue(cue: super::VoiceCue) {
        #[cfg(target_os = "android")]
        let _ = cue;
        #[cfg(not(target_os = "android"))]
        {
            std::thread::Builder::new()
                .name("vibecord-cue".into())
                .spawn(move || {
                    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
                    let host = cpal::default_host();
                    let Some(device) = host.default_output_device() else {
                        return;
                    };
                    let Ok(def_cfg) = device.default_output_config() else {
                        return;
                    };
                    let sr = def_cfg.sample_rate().0 as f32;
                    let ch = def_cfg.channels() as usize;
                    let notes: &[(f32, f32, f32)] = match cue {
                        super::VoiceCue::Join => &[(523.25, 0.0, 0.075), (659.25, 0.065, 0.11)],
                        super::VoiceCue::Leave => &[(493.88, 0.0, 0.075), (349.23, 0.065, 0.115)],
                        super::VoiceCue::PeerJoin => &[(587.33, 0.0, 0.06), (783.99, 0.055, 0.085)],
                        super::VoiceCue::PeerLeave => &[(523.25, 0.0, 0.06), (392.0, 0.055, 0.085)],
                        super::VoiceCue::Mute => &[(330.0, 0.0, 0.05), (247.0, 0.045, 0.065)],
                        super::VoiceCue::Unmute => &[(392.0, 0.0, 0.05), (523.25, 0.045, 0.065)],
                        super::VoiceCue::Deafen => &[(293.66, 0.0, 0.06), (196.0, 0.055, 0.085)],
                        super::VoiceCue::Undeafen => &[(293.66, 0.0, 0.06), (440.0, 0.055, 0.085)],
                    };
                    let total_secs = notes
                        .iter()
                        .map(|(_, d, dur)| d + dur)
                        .fold(0.0f32, f32::max)
                        + 0.02;
                    let total_frames = (total_secs * sr).ceil() as usize;
                    let mut mono = vec![0.0f32; total_frames];
                    for &(freq, delay, dur) in notes {
                        let start = (delay * sr) as usize;
                        let len = (dur * sr) as usize;
                        let attack = (0.012 * sr).max(1.0);
                        for i in 0..len {
                            let idx = start + i;
                            if idx >= total_frames {
                                break;
                            }
                            let t = i as f32 / sr;
                            let env = if (i as f32) < attack {
                                (i as f32) / attack
                            } else {
                                let rem = 1.0 - ((i as f32 - attack) / (len as f32 - attack).max(1.0));
                                rem.clamp(0.0, 1.0).powi(2)
                            };
                            mono[idx] += (2.0 * std::f32::consts::PI * freq * t).sin() * 0.16 * env;
                        }
                    }
                    let pos = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    let pos_cb = pos.clone();
                    let cfg: cpal::StreamConfig = def_cfg.into();
                    let Ok(stream) = device.build_output_stream(
                        &cfg,
                        move |out: &mut [f32], _| {
                            let mut idx = pos_cb.load(Ordering::Relaxed);
                            for frame in out.chunks_mut(ch) {
                                let sample = mono.get(idx).copied().unwrap_or(0.0);
                                for s in frame.iter_mut() {
                                    *s = sample;
                                }
                                idx = idx.saturating_add(1);
                            }
                            pos_cb.store(idx, Ordering::Relaxed);
                        },
                        |_| {},
                        None,
                    ) else {
                        return;
                    };
                    if stream.play().is_ok() {
                        std::thread::sleep(std::time::Duration::from_secs_f32(total_secs + 0.05));
                    }
                })
                .ok();
        }
    }

    type StreamChangedCb = Arc<dyn Fn(bool) + Send + Sync>;
    type StreamFrameCb = Arc<dyn Fn(Vec<u8>) + Send + Sync>;
    type SignalCb = Arc<dyn Fn(String, RtcSignalPayload) + Send + Sync>;
    type SpeakingCb = Arc<dyn Fn(String, bool) + Send + Sync>;

    #[derive(Default)]
    pub struct VoiceBridge {
        self_device_id: String,
        ice_servers: Vec<IceServer>,
        stop_capture: Option<Arc<AtomicBool>>,
        on_signal: Option<SignalCb>,
        on_stream_changed: Option<StreamChangedCb>,
        on_stream_frame: Option<StreamFrameCb>,
        on_speaking: Option<SpeakingCb>,
        #[cfg(not(target_os = "android"))]
        desktop_voice: crate::voice::DesktopVoice,
    }

    impl VoiceBridge {
        pub fn configure(
            &mut self,
            self_device_id: &str,
            ice_servers: &[IceServer],
            on_signal: impl Fn(String, RtcSignalPayload) + Send + Sync + 'static,
            on_stream_changed: impl Fn(bool) + Send + Sync + 'static,
            on_stream_frame: impl Fn(Vec<u8>) + Send + Sync + 'static,
            on_speaking: impl Fn(String, bool) + Send + Sync + 'static,
        ) {
            self.stop_capture_thread();
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.stop();
            self.self_device_id = self_device_id.to_owned();
            self.ice_servers = ice_servers.to_vec();
            self.on_signal = Some(Arc::new(on_signal));
            self.on_stream_changed = Some(Arc::new(on_stream_changed));
            self.on_stream_frame = Some(Arc::new(on_stream_frame));
            self.on_speaking = Some(Arc::new(on_speaking));
        }

        pub fn join(&mut self, peer_device_ids: &[String]) {
            #[cfg(target_os = "android")]
            let _ = peer_device_ids;
            #[cfg(not(target_os = "android"))]
            if let (Some(on_sig), Some(on_spk)) = (self.on_signal.clone(), self.on_speaking.clone())
            {
                self.desktop_voice.start(
                    self.self_device_id.clone(),
                    self.ice_servers.clone(),
                    peer_device_ids.to_vec(),
                    on_sig,
                    on_spk,
                );
            }
        }

        pub fn sync_peers(&self, peer_device_ids: &[String]) {
            #[cfg(target_os = "android")]
            let _ = peer_device_ids;
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.sync_peers(peer_device_ids);
        }

        pub fn leave(&mut self) {
            self.stop_capture_thread();
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.stop();
        }

        pub fn set_muted(&self, muted: bool) {
            #[cfg(target_os = "android")]
            let _ = muted;
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.set_muted(muted);
        }

        pub fn set_deafened(&self, deafened: bool) {
            #[cfg(target_os = "android")]
            let _ = deafened;
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.set_deafened(deafened);
        }

        pub fn handle_signal(&self, from_device_id: &str, payload: &RtcSignalPayload) {
            #[cfg(target_os = "android")]
            let _ = (from_device_id, payload);
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.handle_signal(from_device_id, payload);
        }

        pub fn handle_relay_video(&self, _device_id: &str, _is_keyframe: bool, _annex_b: &[u8]) {}
        pub fn remove_relay_video(&self, _device_id: &str) {}

        pub fn supports_media(&self) -> bool {
            !cfg!(target_os = "android")
        }

        pub fn supports_screen_share(&self) -> bool {
            !cfg!(target_os = "android")
        }

        fn stop_capture_thread(&mut self) {
            if let Some(flag) = self.stop_capture.take() {
                flag.store(true, Ordering::Relaxed);
                if let Some(cb) = &self.on_stream_changed {
                    cb(false);
                }
            }
        }

        pub fn toggle_screen_share(&mut self) -> Result<bool, String> {
            if self.stop_capture.is_some() {
                self.stop_capture_thread();
                return Ok(false);
            }
            #[cfg(target_os = "android")]
            {
                Err("Android can watch live H.264 streams; broadcasting uses desktop or web".into())
            }
            #[cfg(not(target_os = "android"))]
            {
                let Some(on_frame) = self.on_stream_frame.clone() else {
                    return Err("Not connected to a server".into());
                };
                let Some(on_changed) = self.on_stream_changed.clone() else {
                    return Err("Not connected to a server".into());
                };
                let stop = Arc::new(AtomicBool::new(false));
                let stop_bg = stop.clone();
                self.stop_capture = Some(stop);
                on_changed(true);

                std::thread::Builder::new()
                    .name("vibecord-h264-share".into())
                    .spawn(move || {
                        run_desktop_h264_capture(stop_bg, on_frame);
                        on_changed(false);
                    })
                    .map_err(|e| format!("Failed to start capture thread: {e}"))?;
                Ok(true)
            }
        }
    }

    impl Drop for VoiceBridge {
        fn drop(&mut self) {
            if let Some(flag) = self.stop_capture.take() {
                flag.store(true, Ordering::Relaxed);
            }
        }
    }

    #[cfg(not(target_os = "android"))]
    fn make_h264_encoder() -> Result<openh264::encoder::Encoder, String> {
        use openh264::{
            OpenH264API,
            encoder::{
                BitRate, Complexity, Encoder, EncoderConfig, FrameRate, IntraFramePeriod, Profile,
                UsageType, VuiConfig,
            },
        };
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(2_200_000))
            .max_frame_rate(FrameRate::from_hz(30.0))
            .usage_type(UsageType::ScreenContentRealTime)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .intra_frame_period(IntraFramePeriod::from_num_frames(60))
            .vui(VuiConfig::bt709());
        Encoder::with_api_config(OpenH264API::from_source(), cfg)
            .map_err(|e| format!("OpenH264 encoder init failed: {e}"))
    }

    #[cfg(not(target_os = "android"))]
    fn wrap_h264_packet(is_keyframe: bool, annex_b: &[u8]) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(2 + annex_b.len());
        pkt.push(0x02);
        pkt.push(if is_keyframe { 1 } else { 0 });
        pkt.extend_from_slice(annex_b);
        pkt
    }

    #[cfg(target_os = "windows")]
    fn run_desktop_h264_capture(stop: Arc<AtomicBool>, on_frame: StreamFrameCb) {
        use openh264::{
            encoder::FrameType,
            formats::{BgraSliceU8, YUVBuffer},
        };
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SRCCOPY, SelectObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };

        let Ok(mut encoder) = make_h264_encoder() else {
            return;
        };
        let interval = std::time::Duration::from_millis(33);
        let mut frame_idx = 0u64;
        let mut encoded_buf = Vec::with_capacity(64 * 1024);

        while !stop.load(Ordering::Relaxed) {
            let started = std::time::Instant::now();
            let captured = unsafe {
                let w = GetSystemMetrics(SM_CXSCREEN);
                let h = GetSystemMetrics(SM_CYSCREEN);
                if w < 16 || h < 16 {
                    None
                } else {
                    let screen_dc = GetDC(std::ptr::null_mut());
                    if screen_dc.is_null() {
                        None
                    } else {
                        let mem_dc = CreateCompatibleDC(screen_dc);
                        let bmp = CreateCompatibleBitmap(screen_dc, w, h);
                        let old = SelectObject(mem_dc, bmp);
                        let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, 0, 0, SRCCOPY);
                        let mut bmi = BITMAPINFO {
                            bmiHeader: BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: w,
                                biHeight: -h,
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB,
                                biSizeImage: 0,
                                biXPelsPerMeter: 0,
                                biYPelsPerMeter: 0,
                                biClrUsed: 0,
                                biClrImportant: 0,
                            },
                            bmiColors: [std::mem::zeroed()],
                        };
                        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
                        let rows = if ok != 0 {
                            GetDIBits(
                                mem_dc,
                                bmp,
                                0,
                                h as u32,
                                bgra.as_mut_ptr().cast(),
                                &mut bmi,
                                DIB_RGB_COLORS,
                            )
                        } else {
                            0
                        };
                        SelectObject(mem_dc, old);
                        DeleteObject(bmp);
                        DeleteDC(mem_dc);
                        ReleaseDC(std::ptr::null_mut(), screen_dc);
                        if rows > 0 {
                            Some((bgra, w as usize, h as usize))
                        } else {
                            None
                        }
                    }
                }
            };

            if let Some((bgra, w, h)) = captured {
                let (dw, dh, scaled) = downscale_bgra_even(&bgra, w, h, 1280);
                let yuv = YUVBuffer::from_bgra8_source(BgraSliceU8::new(&scaled, (dw, dh)));
                if frame_idx % 60 == 0 {
                    encoder.force_intra_frame();
                }
                if let Ok(bs) = encoder.encode(&yuv) {
                    let ft = bs.frame_type();
                    if ft != FrameType::Skip && ft != FrameType::Invalid {
                        encoded_buf.clear();
                        bs.write_vec(&mut encoded_buf);
                        if !encoded_buf.is_empty() {
                            let is_key = matches!(ft, FrameType::IDR | FrameType::I);
                            on_frame(wrap_h264_packet(is_key, &encoded_buf));
                        }
                    }
                }
                frame_idx += 1;
            }
            if let Some(rem) = interval.checked_sub(started.elapsed()) {
                std::thread::sleep(rem);
            }
        }
    }

    #[cfg(target_os = "windows")]
    fn downscale_bgra_even(src: &[u8], w: usize, h: usize, max_w: usize) -> (usize, usize, Vec<u8>) {
        let mut dw = if w > max_w { max_w } else { w };
        let mut dh = (h * dw) / w;
        dw = (dw & !1).max(16);
        dh = (dh & !1).max(16);
        if dw == w && dh == h {
            return (w, h, src.to_vec());
        }
        let mut out = vec![0u8; dw * dh * 4];
        for y in 0..dh {
            let sy = (y * h) / dh;
            for x in 0..dw {
                let sx = (x * w) / dw;
                let si = (sy * w + sx) * 4;
                let di = (y * dw + x) * 4;
                out[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
        (dw, dh, out)
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn run_desktop_h264_capture(stop: Arc<AtomicBool>, on_frame: StreamFrameCb) {
        use std::io::Read;
        use std::process::{Command, Stdio};

        // 1. Primary Linux X11 path: single persistent ffmpeg x11grab -> 30 fps H.264 Annex-B pipe.
        if let Ok(display) = std::env::var("DISPLAY") {
            if let Ok(mut child) = Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "x11grab",
                    "-framerate",
                    "30",
                    "-i",
                    &display,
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
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdout) = child.stdout.take() {
                    let mut raw = Vec::<u8>::with_capacity(128 * 1024);
                    let mut au = Vec::<u8>::with_capacity(64 * 1024);
                    let mut au_is_key = false;
                    let mut chunk = [0u8; 16384];
                    while !stop.load(Ordering::Relaxed) {
                        match stdout.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&chunk[..n]);
                                drain_annex_b_aus(&mut raw, &mut au, &mut au_is_key, &on_frame);
                            }
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        // 2. Wayland fallback: grim PNG/PPM -> OpenH264 real-time screen encoder.
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            use openh264::{
                encoder::FrameType,
                formats::{RgbSliceU8, YUVBuffer},
            };
            if let Ok(mut encoder) = make_h264_encoder() {
                let interval = std::time::Duration::from_millis(66);
                let mut frame_idx = 0u64;
                let mut encoded_buf = Vec::with_capacity(64 * 1024);
                while !stop.load(Ordering::Relaxed) {
                    let started = std::time::Instant::now();
                    let Ok(out) = Command::new("grim").args(["-t", "ppm", "-"]).output() else {
                        break;
                    };
                    if !out.status.success() || out.stdout.is_empty() {
                        break;
                    }
                    if let Ok(img) = image::load_from_memory(&out.stdout) {
                        let rgb = img.to_rgb8();
                        let (w, h) = rgb.dimensions();
                        let max_w = 1280u32;
                        let target_w = (w.min(max_w) & !1).max(16);
                        let target_h = (((h as u64 * target_w as u64) / w.max(1) as u64) as u32 & !1)
                            .max(16);
                        let resized = if target_w != w || target_h != h {
                            image::imageops::resize(
                                &rgb,
                                target_w,
                                target_h,
                                image::imageops::FilterType::Triangle,
                            )
                        } else {
                            rgb
                        };
                        let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(
                            resized.as_raw(),
                            (resized.width() as usize, resized.height() as usize),
                        ));
                        if frame_idx % 30 == 0 {
                            encoder.force_intra_frame();
                        }
                        if let Ok(bs) = encoder.encode(&yuv) {
                            let ft = bs.frame_type();
                            if ft != FrameType::Skip && ft != FrameType::Invalid {
                                encoded_buf.clear();
                                bs.write_vec(&mut encoded_buf);
                                if !encoded_buf.is_empty() {
                                    let is_key = matches!(ft, FrameType::IDR | FrameType::I);
                                    on_frame(wrap_h264_packet(is_key, &encoded_buf));
                                }
                            }
                        }
                        frame_idx += 1;
                    }
                    if let Some(rem) = interval.checked_sub(started.elapsed()) {
                        std::thread::sleep(rem);
                    }
                }
            }
        }
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn drain_annex_b_aus(
        raw: &mut Vec<u8>,
        au: &mut Vec<u8>,
        au_is_key: &mut bool,
        on_frame: &StreamFrameCb,
    ) {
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
        for pair in starts.windows(2) {
            let (s0, sc_len) = pair[0];
            let (s1, _) = pair[1];
            if s0 + sc_len >= s1 {
                continue;
            }
            let nal_type = raw[s0 + sc_len] & 0x1f;
            au.extend_from_slice(&raw[s0..s1]);
            if nal_type == 5 {
                *au_is_key = true;
            }
            if nal_type == 1 || nal_type == 5 {
                on_frame(wrap_h264_packet(*au_is_key, au));
                au.clear();
                *au_is_key = false;
            }
        }
        let keep_from = starts.last().unwrap().0;
        raw.drain(..keep_from);
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use vibecord_proto::{IceServer, RtcSignalPayload};
    use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = configure)]
        fn rtc_configure(
            self_device_id: &str,
            ice_servers_json: &str,
            send_signal: &js_sys::Function,
            on_stream_changed: &js_sys::Function,
            send_frame: &js_sys::Function,
            on_speaking: &js_sys::Function,
        );
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = playCue)]
        fn rtc_play_cue(name: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = joinVoice)]
        fn rtc_join_voice(peer_ids_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = syncPeers)]
        fn rtc_sync_peers(peer_ids_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = leaveVoice)]
        fn rtc_leave_voice();
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = setMuted)]
        fn rtc_set_muted(muted: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = setDeafened)]
        fn rtc_set_deafened(deafened: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = toggleScreenShare)]
        fn rtc_toggle_screen_share();
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = handleSignal)]
        fn rtc_handle_signal(from_device_id: &str, payload_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = handleRelayVideo)]
        fn rtc_handle_relay_video(device_id: &str, is_keyframe: bool, data: &[u8]);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = removeRelayVideo)]
        fn rtc_remove_relay_video(device_id: &str);

        #[wasm_bindgen(js_namespace = window, js_name = __vibecordPickFile)]
        fn web_pick_file(cb: &js_sys::Function);

        #[wasm_bindgen(js_namespace = ["window", "__vibecordIme"], js_name = configure)]
        fn ime_configure(
            on_sync: &js_sys::Function,
            on_enter: &js_sys::Function,
            on_paste_text: &js_sys::Function,
            on_paste_image: &js_sys::Function,
            on_drop_file: &js_sys::Function,
            on_drag_hover: &js_sys::Function,
        );
        #[wasm_bindgen(js_namespace = ["window", "__vibecordIme"], js_name = focus)]
        fn ime_focus(multiline: bool, text: &str, anchor_u16: u32, focus_u16: u32);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordIme"], js_name = sync)]
        fn ime_sync(text: &str, anchor_u16: u32, focus_u16: u32, force: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordIme"], js_name = blur)]
        fn ime_blur();
        #[wasm_bindgen(js_namespace = ["window", "__vibecordIme"], js_name = requestPaste)]
        fn ime_request_paste();

        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = configure)]
        fn media_configure(on_nav: &js_sys::Function, on_close: &js_sys::Function);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = saveFile)]
        fn media_save_file(filename: &str, mime: &str, bytes: &[u8]);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = openExternal)]
        fn media_open_external(filename: &str, mime: &str, bytes: &[u8]);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = decodeImage)]
        fn media_decode_image(id: &str, mime: &str, bytes: &[u8], cb: &js_sys::Function);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = extractVideoPoster)]
        fn media_extract_video_poster(id: &str, mime: &str, bytes: &[u8], cb: &js_sys::Function);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = openVideo)]
        fn media_open_video(
            id: &str,
            filename: &str,
            mime: &str,
            bytes: &[u8],
            meta: &str,
            has_prev: bool,
            has_next: bool,
        );
        #[wasm_bindgen(js_namespace = ["window", "__vibecordMedia"], js_name = closeVideo)]
        fn media_close_video();
    }

    pub fn open_url(url: &str) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        if let Some(w) = web_sys::window() {
            let _ = w.open_with_url_and_target(url, "_blank");
        }
    }

    pub fn save_file(filename: &str, mime: &str, bytes: &[u8]) -> Result<String, String> {
        media_save_file(filename, mime, bytes);
        Ok(format!("Downloading {filename}"))
    }

    pub fn open_temp_file(_id: &str, filename: &str, mime: &str, bytes: &[u8]) -> Result<(), String> {
        media_open_external(filename, mime, bytes);
        Ok(())
    }

    pub fn configure_web_media(
        on_nav: impl Fn(i32) + 'static,
        on_close: impl Fn() + 'static,
    ) {
        let nav_cb = Closure::wrap(Box::new(move |delta: i32| on_nav(delta)) as Box<dyn FnMut(i32)>);
        let close_cb = Closure::wrap(Box::new(move || on_close()) as Box<dyn FnMut()>);
        media_configure(nav_cb.as_ref().unchecked_ref(), close_cb.as_ref().unchecked_ref());
        nav_cb.forget();
        close_cb.forget();
    }

    pub fn decode_web_image(
        id: String,
        mime: String,
        bytes: Vec<u8>,
        on_ready: impl Fn(String, u32, u32, Vec<u8>) + 'static,
    ) {
        let cb = Closure::once(Box::new(move |aid: String, w: u32, h: u32, data: js_sys::Uint8Array| {
            on_ready(aid, w, h, data.to_vec());
        }) as Box<dyn FnOnce(String, u32, u32, js_sys::Uint8Array)>);
        media_decode_image(&id, &mime, &bytes, cb.as_ref().unchecked_ref());
        cb.forget();
    }

    pub fn extract_video_poster(
        id: String,
        _filename: String,
        mime: String,
        bytes: Vec<u8>,
        on_ready: impl Fn(String, u32, u32, Vec<u8>, f32) + 'static,
    ) {
        let cb = Closure::once(Box::new(
            move |aid: String, w: u32, h: u32, data: js_sys::Uint8Array, dur: f32| {
                on_ready(aid, w, h, data.to_vec(), dur);
            },
        ) as Box<dyn FnOnce(String, u32, u32, js_sys::Uint8Array, f32)>);
        media_extract_video_poster(&id, &mime, &bytes, cb.as_ref().unchecked_ref());
        cb.forget();
    }

    pub fn open_web_video_viewer(
        id: &str,
        filename: &str,
        mime: &str,
        bytes: &[u8],
        meta: &str,
        has_prev: bool,
        has_next: bool,
    ) {
        media_open_video(id, filename, mime, bytes, meta, has_prev, has_next);
    }

    pub fn close_web_video_viewer() {
        media_close_video();
    }

    pub fn read_clipboard_png() -> Option<Vec<u8>> {
        None
    }

    pub fn pick_web_file(on_picked: impl Fn(String, String, Vec<u8>) + 'static) {
        let cb = Closure::once(Box::new(move |name: String, mime: String, data: js_sys::Uint8Array| {
            on_picked(name, mime, data.to_vec());
        }) as Box<dyn FnOnce(String, String, js_sys::Uint8Array)>);
        web_pick_file(cb.as_ref().unchecked_ref());
        cb.forget();
    }

    pub fn configure_web_ime(
        on_sync: impl Fn(String, usize, usize, Option<usize>, Option<usize>) + 'static,
        on_enter: impl Fn(bool) + 'static,
        on_paste_text: impl Fn(String) + 'static,
        on_paste_image: impl Fn(String, String, Vec<u8>) + 'static,
        on_drop_file: impl Fn(String, String, Vec<u8>) + 'static,
        on_drag_hover: impl Fn(bool) + 'static,
    ) {
        let sync_cb = Closure::wrap(Box::new(
            move |text: String, anchor: u32, focus: u32, comp_start: i32, comp_end: i32| {
                let cs = (comp_start >= 0).then_some(comp_start as usize);
                let ce = (comp_end >= 0).then_some(comp_end as usize);
                on_sync(text, anchor as usize, focus as usize, cs, ce);
            },
        ) as Box<dyn FnMut(String, u32, u32, i32, i32)>);
        let enter_cb = Closure::wrap(Box::new(move |shift: bool| {
            on_enter(shift);
        }) as Box<dyn FnMut(bool)>);
        let paste_text_cb = Closure::wrap(Box::new(move |text: String| {
            on_paste_text(text);
        }) as Box<dyn FnMut(String)>);
        let paste_img_cb = Closure::wrap(Box::new(
            move |name: String, mime: String, data: js_sys::Uint8Array| {
                on_paste_image(name, mime, data.to_vec());
            },
        ) as Box<dyn FnMut(String, String, js_sys::Uint8Array)>);
        let drop_cb = Closure::wrap(Box::new(
            move |name: String, mime: String, data: js_sys::Uint8Array| {
                on_drop_file(name, mime, data.to_vec());
            },
        ) as Box<dyn FnMut(String, String, js_sys::Uint8Array)>);
        let hover_cb = Closure::wrap(Box::new(move |over: bool| {
            on_drag_hover(over);
        }) as Box<dyn FnMut(bool)>);
        ime_configure(
            sync_cb.as_ref().unchecked_ref(),
            enter_cb.as_ref().unchecked_ref(),
            paste_text_cb.as_ref().unchecked_ref(),
            paste_img_cb.as_ref().unchecked_ref(),
            drop_cb.as_ref().unchecked_ref(),
            hover_cb.as_ref().unchecked_ref(),
        );
        sync_cb.forget();
        enter_cb.forget();
        paste_text_cb.forget();
        paste_img_cb.forget();
        drop_cb.forget();
        hover_cb.forget();
    }

    pub fn focus_web_ime(multiline: bool, text: &str, anchor_u16: usize, focus_u16: usize) {
        ime_focus(multiline, text, anchor_u16 as u32, focus_u16 as u32);
    }

    pub fn sync_web_ime(text: &str, anchor_u16: usize, focus_u16: usize, force: bool) {
        ime_sync(text, anchor_u16 as u32, focus_u16 as u32, force);
    }

    pub fn blur_web_ime() {
        ime_blur();
    }

    pub fn request_web_paste() {
        ime_request_paste();
    }

    pub fn set_web_rel_link_visible(visible: bool) {
        if let Some(el) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.get_element_by_id("rel-link"))
        {
            if visible {
                let _ = el.remove_attribute("hidden");
            } else {
                let _ = el.set_attribute("hidden", "");
            }
        }
    }

    #[derive(Default)]
    pub struct VoiceBridge {
        _closures: Vec<JsValue>,
    }

    pub fn play_voice_cue(cue: super::VoiceCue) {
        let name = match cue {
            super::VoiceCue::Join => "join",
            super::VoiceCue::Leave => "leave",
            super::VoiceCue::PeerJoin => "peer_join",
            super::VoiceCue::PeerLeave => "peer_leave",
            super::VoiceCue::Mute => "mute",
            super::VoiceCue::Unmute => "unmute",
            super::VoiceCue::Deafen => "deafen",
            super::VoiceCue::Undeafen => "undeafen",
        };
        rtc_play_cue(name);
    }

    impl VoiceBridge {
        pub fn configure(
            &mut self,
            self_device_id: &str,
            ice_servers: &[IceServer],
            on_signal: impl Fn(String, RtcSignalPayload) + 'static,
            on_stream_changed: impl Fn(bool) + 'static,
            on_stream_frame: impl Fn(Vec<u8>) + 'static,
            on_speaking: impl Fn(String, bool) + 'static,
        ) {
            self._closures.clear();
            let sig_cb = Closure::wrap(Box::new(move |to_device: String, payload_json: String| {
                if let Ok(val) = serde_json::from_str::<RtcSignalPayload>(&payload_json) {
                    on_signal(to_device, val);
                }
            }) as Box<dyn FnMut(String, String)>);
            let stream_cb = Closure::wrap(Box::new(move |streaming: bool| {
                on_stream_changed(streaming);
            }) as Box<dyn FnMut(bool)>);
            let frame_cb = Closure::wrap(Box::new(move |bytes: js_sys::Uint8Array| {
                on_stream_frame(bytes.to_vec());
            }) as Box<dyn FnMut(js_sys::Uint8Array)>);
            let speak_cb = Closure::wrap(Box::new(move |device_id: String, speaking: bool| {
                on_speaking(device_id, speaking);
            }) as Box<dyn FnMut(String, bool)>);
            let ice_json = serde_json::to_string(ice_servers).unwrap_or_else(|_| "[]".into());
            rtc_configure(
                self_device_id,
                &ice_json,
                sig_cb.as_ref().unchecked_ref(),
                stream_cb.as_ref().unchecked_ref(),
                frame_cb.as_ref().unchecked_ref(),
                speak_cb.as_ref().unchecked_ref(),
            );
            self._closures.push(sig_cb.into_js_value());
            self._closures.push(stream_cb.into_js_value());
            self._closures.push(frame_cb.into_js_value());
            self._closures.push(speak_cb.into_js_value());
        }

        pub fn join(&mut self, peer_device_ids: &[String]) {
            let json = serde_json::to_string(peer_device_ids).unwrap_or_else(|_| "[]".into());
            rtc_join_voice(&json);
        }

        pub fn sync_peers(&self, peer_device_ids: &[String]) {
            let json = serde_json::to_string(peer_device_ids).unwrap_or_else(|_| "[]".into());
            rtc_sync_peers(&json);
        }

        pub fn leave(&mut self) {
            rtc_leave_voice();
        }

        pub fn set_muted(&self, muted: bool) {
            rtc_set_muted(muted);
        }

        pub fn set_deafened(&self, deafened: bool) {
            rtc_set_deafened(deafened);
        }

        pub fn toggle_screen_share(&mut self) -> Result<bool, String> {
            rtc_toggle_screen_share();
            Ok(true)
        }

        pub fn handle_signal(&self, from_device_id: &str, payload: &RtcSignalPayload) {
            if let Ok(json) = serde_json::to_string(payload) {
                rtc_handle_signal(from_device_id, &json);
            }
        }

        pub fn handle_relay_video(&self, device_id: &str, is_keyframe: bool, annex_b: &[u8]) {
            rtc_handle_relay_video(device_id, is_keyframe, annex_b);
        }

        pub fn remove_relay_video(&self, device_id: &str) {
            rtc_remove_relay_video(device_id);
        }

        pub fn supports_media(&self) -> bool {
            true
        }

        pub fn supports_screen_share(&self) -> bool {
            true
        }
    }
}

pub use imp::{
    VoiceBridge, extract_video_poster, open_temp_file, open_url, play_voice_cue,
    read_clipboard_png, save_file,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::no_window_cmd;
#[cfg(target_arch = "wasm32")]
pub use imp::{
    blur_web_ime, close_web_video_viewer, configure_web_ime, configure_web_media, decode_web_image,
    focus_web_ime, open_web_video_viewer, pick_web_file, request_web_paste,
    set_web_rel_link_visible, sync_web_ime,
};
