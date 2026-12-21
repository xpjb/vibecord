#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use vibenet_proto::IceServer;

    pub fn open_url(url: &str) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        #[cfg(target_os = "windows")]
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("open").arg(url).spawn();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }

    pub fn read_clipboard_png() -> Option<Vec<u8>> {
        #[cfg(not(target_os = "android"))]
        {
            let mut cb = arboard::Clipboard::new().ok()?;
            let img = cb.get_image().ok()?;
            let buf = image::RgbaImage::from_raw(
                img.width as u32,
                img.height as u32,
                img.bytes.into_owned(),
            )?;
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(buf)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .ok()?;
            Some(png)
        }
        #[cfg(target_os = "android")]
        {
            None
        }
    }

    type StreamChangedCb = Arc<dyn Fn(bool) + Send + Sync>;
    type StreamFrameCb = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

    #[derive(Default)]
    pub struct VoiceBridge {
        stop_capture: Option<Arc<AtomicBool>>,
        on_stream_changed: Option<StreamChangedCb>,
        on_stream_frame: Option<StreamFrameCb>,
    }

    impl VoiceBridge {
        pub fn configure(
            &mut self,
            _self_device_id: &str,
            _ice_servers: &[IceServer],
            _on_signal: impl Fn(String, serde_json::Value) + Send + Sync + 'static,
            on_stream_changed: impl Fn(bool) + Send + Sync + 'static,
            on_stream_frame: impl Fn(Vec<u8>) + Send + Sync + 'static,
        ) {
            self.stop_capture_thread();
            self.on_stream_changed = Some(Arc::new(on_stream_changed));
            self.on_stream_frame = Some(Arc::new(on_stream_frame));
        }

        pub fn join(&self, _peer_device_ids: &[String]) {}
        pub fn sync_peers(&self, _peer_device_ids: &[String]) {}

        pub fn leave(&mut self) {
            self.stop_capture_thread();
        }

        pub fn set_muted(&self, _muted: bool) {}
        pub fn set_deafened(&self, _deafened: bool) {}
        pub fn handle_signal(&self, _from_device_id: &str, _payload: &serde_json::Value) {}

        pub fn supports_media(&self) -> bool {
            false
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
                Err("Android can watch live streams; broadcasting uses desktop or web".into())
            }
            #[cfg(not(target_os = "android"))]
            {
                let Some(on_frame) = self.on_stream_frame.clone() else {
                    return Err("Not connected to a server".into());
                };
                let Some(on_changed) = self.on_stream_changed.clone() else {
                    return Err("Not connected to a server".into());
                };
                let first_frame = capture_desktop_jpeg()?;
                on_frame(first_frame);
                on_changed(true);

                let stop = Arc::new(AtomicBool::new(false));
                let stop_bg = stop.clone();
                self.stop_capture = Some(stop);
                std::thread::Builder::new()
                    .name("ripcord-screen-share".into())
                    .spawn(move || {
                        let interval = std::time::Duration::from_millis(90);
                        let mut consecutive_failures = 0u32;
                        while !stop_bg.load(Ordering::Relaxed) {
                            let started = std::time::Instant::now();
                            match capture_desktop_jpeg() {
                                Ok(jpeg) => {
                                    consecutive_failures = 0;
                                    if !stop_bg.load(Ordering::Relaxed) {
                                        on_frame(jpeg);
                                    }
                                }
                                Err(_) => {
                                    consecutive_failures += 1;
                                    if consecutive_failures >= 15 {
                                        break;
                                    }
                                }
                            }
                            if let Some(rem) = interval.checked_sub(started.elapsed()) {
                                std::thread::sleep(rem);
                            }
                        }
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

    #[cfg(target_os = "windows")]
    fn capture_desktop_jpeg() -> Result<Vec<u8>, String> {
        use image::{ImageBuffer, Rgb, codecs::jpeg::JpegEncoder, imageops::FilterType};
        use windows_sys::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap,
            CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
            ReleaseDC, SRCCOPY, SelectObject,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };

        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN);
            let h = GetSystemMetrics(SM_CYSCREEN);
            if w <= 0 || h <= 0 {
                return Err("Unable to read Windows screen dimensions".into());
            }
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return Err("GetDC failed".into());
            }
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
            if rows == 0 {
                return Err("BitBlt/GetDIBits screen capture failed".into());
            }
            let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
            for px in bgra.chunks_exact(4) {
                rgb.push(px[2]);
                rgb.push(px[1]);
                rgb.push(px[0]);
            }
            let img = ImageBuffer::<Rgb<u8>, _>::from_raw(w as u32, h as u32, rgb)
                .ok_or("Invalid Windows screen buffer")?;
            let max_w = 1280u32;
            let resized = if (w as u32) > max_w {
                let new_h = ((h as u64) * (max_w as u64) / (w as u64)).max(1) as u32;
                image::imageops::resize(&img, max_w, new_h, FilterType::Triangle)
            } else {
                img
            };
            let mut out = Vec::with_capacity(96 * 1024);
            let mut enc = JpegEncoder::new_with_quality(&mut out, 72);
            enc.encode(
                resized.as_raw(),
                resized.width(),
                resized.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| format!("JPEG encode failed: {e}"))?;
            Ok(out)
        }
    }

    #[cfg(all(unix, not(target_os = "android")))]
    fn capture_desktop_jpeg() -> Result<Vec<u8>, String> {
        use std::process::Command;

        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            if let Ok(out) = Command::new("grim").args(["-t", "jpeg", "-q", "72", "-"]).output() {
                if out.status.success() && !out.stdout.is_empty() {
                    return Ok(out.stdout);
                }
            }
        }
        if let Ok(display) = std::env::var("DISPLAY") {
            if let Ok(out) = Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "x11grab",
                    "-i",
                    &display,
                    "-vframes",
                    "1",
                    "-vf",
                    "scale='min(1280,iw)':-2",
                    "-f",
                    "image2pipe",
                    "-vcodec",
                    "mjpeg",
                    "-q:v",
                    "7",
                    "-",
                ])
                .output()
            {
                if out.status.success() && !out.stdout.is_empty() {
                    return Ok(out.stdout);
                }
            }
            if let Ok(out) = Command::new("import")
                .args(["-window", "root", "-resize", "1280x720>", "-quality", "72", "jpg:-"])
                .output()
            {
                if out.status.success() && !out.stdout.is_empty() {
                    return Ok(out.stdout);
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            let tmp = std::env::temp_dir().join("ripcord_cap.jpg");
            if let Ok(st) = Command::new("screencapture")
                .args(["-x", "-t", "jpg", tmp.to_str().unwrap_or("/tmp/ripcord_cap.jpg")])
                .status()
            {
                if st.success() {
                    if let Ok(bytes) = std::fs::read(&tmp) {
                        let _ = std::fs::remove_file(&tmp);
                        return Ok(bytes);
                    }
                }
            }
        }
        Err("Screen share requires grim (Wayland), ffmpeg, or ImageMagick import (X11)".into())
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use vibenet_proto::IceServer;
    use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = configure)]
        fn rtc_configure(
            self_device_id: &str,
            ice_servers_json: &str,
            send_signal: &js_sys::Function,
            on_stream_changed: &js_sys::Function,
            send_frame: &js_sys::Function,
        );
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = joinVoice)]
        fn rtc_join_voice(peer_ids_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = syncPeers)]
        fn rtc_sync_peers(peer_ids_json: &str);
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = leaveVoice)]
        fn rtc_leave_voice();
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = setMuted)]
        fn rtc_set_muted(muted: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = setDeafened)]
        fn rtc_set_deafened(deafened: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = toggleScreenShare)]
        fn rtc_toggle_screen_share();
        #[wasm_bindgen(js_namespace = ["window", "__vibenetRtc"], js_name = handleSignal)]
        fn rtc_handle_signal(from_device_id: &str, payload_json: &str);

        #[wasm_bindgen(js_namespace = window, js_name = __vibenetPickFile)]
        fn web_pick_file(cb: &js_sys::Function);

        #[wasm_bindgen(js_namespace = ["window", "__vibenetIme"], js_name = configure)]
        fn ime_configure(
            on_text: &js_sys::Function,
            on_backspace: &js_sys::Function,
            on_enter: &js_sys::Function,
        );
        #[wasm_bindgen(js_namespace = ["window", "__vibenetIme"], js_name = focus)]
        fn ime_focus(multiline: bool);
        #[wasm_bindgen(js_namespace = ["window", "__vibenetIme"], js_name = blur)]
        fn ime_blur();
    }

    pub fn open_url(url: &str) {
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return;
        }
        if let Some(w) = web_sys::window() {
            let _ = w.open_with_url_and_target(url, "_blank");
        }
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
        on_text: impl Fn(String) + 'static,
        on_backspace: impl Fn() + 'static,
        on_enter: impl Fn(bool) + 'static,
    ) {
        let text_cb = Closure::wrap(Box::new(move |text: String| {
            on_text(text);
        }) as Box<dyn FnMut(String)>);
        let bs_cb = Closure::wrap(Box::new(move || {
            on_backspace();
        }) as Box<dyn FnMut()>);
        let enter_cb = Closure::wrap(Box::new(move |shift: bool| {
            on_enter(shift);
        }) as Box<dyn FnMut(bool)>);
        ime_configure(
            text_cb.as_ref().unchecked_ref(),
            bs_cb.as_ref().unchecked_ref(),
            enter_cb.as_ref().unchecked_ref(),
        );
        text_cb.forget();
        bs_cb.forget();
        enter_cb.forget();
    }

    pub fn focus_web_ime(multiline: bool) {
        ime_focus(multiline);
    }

    pub fn blur_web_ime() {
        ime_blur();
    }

    #[derive(Default)]
    pub struct VoiceBridge {
        _closures: Vec<JsValue>,
    }

    impl VoiceBridge {
        pub fn configure(
            &mut self,
            self_device_id: &str,
            ice_servers: &[IceServer],
            on_signal: impl Fn(String, serde_json::Value) + 'static,
            on_stream_changed: impl Fn(bool) + 'static,
            on_stream_frame: impl Fn(Vec<u8>) + 'static,
        ) {
            self._closures.clear();
            let sig_cb = Closure::wrap(Box::new(move |to_device: String, payload_json: String| {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&payload_json) {
                    on_signal(to_device, val);
                }
            }) as Box<dyn FnMut(String, String)>);
            let stream_cb = Closure::wrap(Box::new(move |streaming: bool| {
                on_stream_changed(streaming);
            }) as Box<dyn FnMut(bool)>);
            let frame_cb = Closure::wrap(Box::new(move |bytes: js_sys::Uint8Array| {
                on_stream_frame(bytes.to_vec());
            }) as Box<dyn FnMut(js_sys::Uint8Array)>);
            let ice_json = serde_json::to_string(ice_servers).unwrap_or_else(|_| "[]".into());
            rtc_configure(
                self_device_id,
                &ice_json,
                sig_cb.as_ref().unchecked_ref(),
                stream_cb.as_ref().unchecked_ref(),
                frame_cb.as_ref().unchecked_ref(),
            );
            self._closures.push(sig_cb.into_js_value());
            self._closures.push(stream_cb.into_js_value());
            self._closures.push(frame_cb.into_js_value());
        }

        pub fn join(&self, peer_device_ids: &[String]) {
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

        pub fn handle_signal(&self, from_device_id: &str, payload: &serde_json::Value) {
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

pub use imp::{VoiceBridge, open_url, read_clipboard_png};
#[cfg(target_arch = "wasm32")]
pub use imp::{blur_web_ime, configure_web_ime, focus_web_ime, pick_web_file};
