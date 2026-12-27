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
    #[cfg(not(target_os = "android"))]
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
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

    #[cfg(not(target_os = "android"))]
    pub fn pick_file(images_only: bool) -> Option<std::path::PathBuf> {
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let mut dialog = rfd::FileDialog::new();
            if images_only {
                dialog = dialog.add_filter(
                    "Images",
                    &["png", "jpg", "jpeg", "webp", "gif", "avif", "bmp"],
                );
            }
            dialog.pick_file()
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        {
            let mut z = std::process::Command::new("zenity");
            z.arg("--file-selection");
            if images_only {
                z.arg("--file-filter=Images | *.png *.jpg *.jpeg *.webp *.gif *.avif *.bmp");
            }
            match z.output() {
                Ok(out) => {
                    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                    return (out.status.success() && !s.is_empty()).then(|| s.into());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
            let mut k = std::process::Command::new("kdialog");
            k.args(["--getopenfilename", "."]);
            if images_only {
                k.arg("Images (*.png *.jpg *.jpeg *.webp *.gif *.avif *.bmp)");
            }
            let out = k.output().ok()?;
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            (out.status.success() && !s.is_empty()).then(|| s.into())
        }
    }

    pub fn save_file(filename: &str, _mime: &str, bytes: &[u8]) -> Result<String, String> {
        #[cfg(not(target_os = "android"))]
        {
            let chosen: Option<std::path::PathBuf> = {
                #[cfg(any(target_os = "windows", target_os = "macos"))]
                {
                    rfd::FileDialog::new().set_file_name(filename).save_file()
                }
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
                {
                    match std::process::Command::new("zenity")
                        .args([
                            "--file-selection",
                            "--save",
                            "--confirm-overwrite",
                            &format!("--filename={filename}"),
                        ])
                        .output()
                    {
                        Ok(out) => {
                            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                            (out.status.success() && !s.is_empty()).then(|| s.into())
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                            std::process::Command::new("kdialog")
                                .args(["--getsavefilename", filename])
                                .output()
                                .ok()
                                .and_then(|out| {
                                    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
                                    (out.status.success() && !s.is_empty()).then(|| s.into())
                                })
                        }
                        Err(_) => None,
                    }
                }
            };
            if let Some(path) = chosen {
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
            if let Ok(decoded) = crate::img::decode_rgba(&png) {
                if decoded.width > 0 && decoded.height > 0 {
                    on_ready(id, decoded.width, decoded.height, decoded.data, duration);
                }
            }
        });
        #[cfg(target_os = "android")]
        {
            let _ = (id, filename, bytes, on_ready);
        }
    }

    pub fn read_clipboard_png() -> Option<Vec<u8>> {
        #[cfg(target_os = "windows")]
        {
            use windows_sys::Win32::System::DataExchange::{
                CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
            };
            use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
            const CF_DIB: u32 = 8;
            unsafe {
                if OpenClipboard(std::ptr::null_mut()) == 0 {
                    return None;
                }
                let png_name: [u16; 4] = [b'P' as u16, b'N' as u16, b'G' as u16, 0];
                let png_fmt = RegisterClipboardFormatW(png_name.as_ptr());
                let mut result = None;
                if png_fmt != 0 {
                    let h = GetClipboardData(png_fmt);
                    if !h.is_null() {
                        let sz = GlobalSize(h);
                        let ptr = GlobalLock(h) as *const u8;
                        if !ptr.is_null() && sz > 8 {
                            result = Some(std::slice::from_raw_parts(ptr, sz).to_vec());
                        }
                        if !ptr.is_null() {
                            GlobalUnlock(h);
                        }
                    }
                }
                if result.is_none() {
                    let h = GetClipboardData(CF_DIB);
                    if !h.is_null() {
                        let sz = GlobalSize(h);
                        let ptr = GlobalLock(h) as *const u8;
                        if !ptr.is_null() && sz >= 40 {
                            let dib = std::slice::from_raw_parts(ptr, sz);
                            let hdr_size = u32::from_le_bytes(dib[0..4].try_into().unwrap()) as usize;
                            let w = i32::from_le_bytes(dib[4..8].try_into().unwrap());
                            let h_signed = i32::from_le_bytes(dib[8..12].try_into().unwrap());
                            let bpp = u16::from_le_bytes(dib[14..16].try_into().unwrap());
                            let comp = u32::from_le_bytes(dib[16..20].try_into().unwrap());
                            if hdr_size >= 40 && w > 0 && h_signed != 0 && (bpp == 32 || bpp == 24) && (comp == 0 || comp == 3) {
                                let w = w as u32;
                                let h_abs = h_signed.unsigned_abs();
                                let top_down = h_signed < 0;
                                let masks_extra = if comp == 3 && hdr_size == 40 { 12 } else { 0 };
                                let pixel_off = hdr_size + masks_extra;
                                let stride = ((w as usize * (bpp as usize / 8)) + 3) & !3;
                                if pixel_off + stride * h_abs as usize <= dib.len() {
                                    let pixels = &dib[pixel_off..];
                                    let mut rgba = vec![0u8; w as usize * h_abs as usize * 4];
                                    let mut has_nonzero_alpha = false;
                                    for y in 0..h_abs as usize {
                                        let src_y = if top_down { y } else { h_abs as usize - 1 - y };
                                        let row = &pixels[src_y * stride..src_y * stride + stride];
                                        for x in 0..w as usize {
                                            let di = (y * w as usize + x) * 4;
                                            if bpp == 32 {
                                                let si = x * 4;
                                                let a = row[si + 3];
                                                if a != 0 {
                                                    has_nonzero_alpha = true;
                                                }
                                                rgba[di] = row[si + 2];
                                                rgba[di + 1] = row[si + 1];
                                                rgba[di + 2] = row[si];
                                                rgba[di + 3] = a;
                                            } else {
                                                let si = x * 3;
                                                rgba[di] = row[si + 2];
                                                rgba[di + 1] = row[si + 1];
                                                rgba[di + 2] = row[si];
                                                rgba[di + 3] = 255;
                                            }
                                        }
                                    }
                                    if bpp == 32 && !has_nonzero_alpha {
                                        for px in rgba.chunks_exact_mut(4) {
                                            px[3] = 255;
                                        }
                                    }
                                    result = crate::img::encode_png(w, h_abs, &rgba).ok();
                                }
                            }
                        }
                        if !ptr.is_null() {
                            GlobalUnlock(h);
                        }
                    }
                }
                CloseClipboard();
                return result;
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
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
            None
        }
        #[cfg(any(target_os = "android", target_os = "macos"))]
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
    type SignalCb = Arc<dyn Fn(String, RtcSignalPayload) + Send + Sync>;
    type SpeakingCb = Arc<dyn Fn(String, bool) + Send + Sync>;
    #[cfg(not(target_os = "android"))]
    type VideoFrameCb = Arc<dyn Fn(String, crate::video::YuvFrame) + Send + Sync>;

    #[derive(Default)]
    pub struct VoiceBridge {
        self_device_id: String,
        ice_servers: Vec<IceServer>,
        on_signal: Option<SignalCb>,
        on_stream_changed: Option<StreamChangedCb>,
        on_speaking: Option<SpeakingCb>,
        #[cfg(not(target_os = "android"))]
        on_video_frame: Option<VideoFrameCb>,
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
            on_speaking: impl Fn(String, bool) + Send + Sync + 'static,
            _on_watched_cleared: impl Fn() + Send + Sync + 'static,
        ) {
            #[cfg(not(target_os = "android"))]
            self.desktop_voice.stop();
            self.self_device_id = self_device_id.to_owned();
            self.ice_servers = ice_servers.to_vec();
            self.on_signal = Some(Arc::new(on_signal));
            self.on_stream_changed = Some(Arc::new(on_stream_changed));
            self.on_speaking = Some(Arc::new(on_speaking));
        }

        pub fn set_watched_streams(&self, _device_ids: &[String]) {}

        #[cfg(not(target_os = "android"))]
        pub fn set_video_frame_cb(
            &mut self,
            cb: impl Fn(String, crate::video::YuvFrame) + Send + Sync + 'static,
        ) {
            self.on_video_frame = Some(Arc::new(cb));
        }

        pub fn join(&mut self, peer_device_ids: &[String]) {
            #[cfg(target_os = "android")]
            let _ = peer_device_ids;
            #[cfg(not(target_os = "android"))]
            if let (Some(on_sig), Some(on_spk), Some(on_st)) = (
                self.on_signal.clone(),
                self.on_speaking.clone(),
                self.on_stream_changed.clone(),
            ) {
                let on_vid = self
                    .on_video_frame
                    .clone()
                    .unwrap_or_else(|| Arc::new(|_, _| {}));
                self.desktop_voice.start(
                    self.self_device_id.clone(),
                    self.ice_servers.clone(),
                    peer_device_ids.to_vec(),
                    on_sig,
                    on_spk,
                    on_vid,
                    on_st,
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

        pub fn supports_media(&self) -> bool {
            !cfg!(target_os = "android")
        }

        pub fn supports_screen_share(&self) -> bool {
            !cfg!(target_os = "android")
        }

        pub fn toggle_screen_share(&mut self) -> Result<bool, String> {
            #[cfg(target_os = "android")]
            {
                Err("Screen sharing requires desktop or web".into())
            }
            #[cfg(not(target_os = "android"))]
            {
                self.desktop_voice.toggle_screen_share()
            }
        }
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
            on_speaking: &js_sys::Function,
            on_watched_cleared: &js_sys::Function,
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
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = setWatchedStreams)]
        fn rtc_set_watched_streams(device_ids_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = toggleScreenShare)]
        fn rtc_toggle_screen_share();
        #[wasm_bindgen(js_namespace = ["window", "__vibecordRtc"], js_name = handleSignal)]
        fn rtc_handle_signal(from_device_id: &str, payload_json: &str);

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
            on_speaking: impl Fn(String, bool) + 'static,
            on_watched_cleared: impl Fn() + 'static,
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
            let speak_cb = Closure::wrap(Box::new(move |device_id: String, speaking: bool| {
                on_speaking(device_id, speaking);
            }) as Box<dyn FnMut(String, bool)>);
            let clear_cb = Closure::wrap(Box::new(move || {
                on_watched_cleared();
            }) as Box<dyn FnMut()>);
            let ice_json = serde_json::to_string(ice_servers).unwrap_or_else(|_| "[]".into());
            rtc_configure(
                self_device_id,
                &ice_json,
                sig_cb.as_ref().unchecked_ref(),
                stream_cb.as_ref().unchecked_ref(),
                speak_cb.as_ref().unchecked_ref(),
                clear_cb.as_ref().unchecked_ref(),
            );
            self._closures.push(sig_cb.into_js_value());
            self._closures.push(stream_cb.into_js_value());
            self._closures.push(speak_cb.into_js_value());
            self._closures.push(clear_cb.into_js_value());
        }

        pub fn set_watched_streams(&self, device_ids: &[String]) {
            let json = serde_json::to_string(device_ids).unwrap_or_else(|_| "[]".into());
            rtc_set_watched_streams(&json);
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
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub use imp::pick_file;
#[cfg(target_arch = "wasm32")]
pub use imp::{
    blur_web_ime, close_web_video_viewer, configure_web_ime, configure_web_media, decode_web_image,
    focus_web_ime, open_web_video_viewer, pick_web_file, request_web_paste,
    set_web_rel_link_visible, sync_web_ime,
};
