#[cfg(not(target_arch = "wasm32"))]
mod imp {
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
        #[cfg(all(unix, not(target_os = "macos")))]
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }

    pub fn read_clipboard_png() -> Option<Vec<u8>> {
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

    #[derive(Default)]
    pub struct VoiceBridge;

    impl VoiceBridge {
        pub fn configure(
            &mut self,
            _self_device_id: &str,
            _ice_servers: &[IceServer],
            _on_signal: impl Fn(String, serde_json::Value) + 'static,
            _on_stream_changed: impl Fn(bool) + 'static,
        ) {
        }

        pub fn join(&self, _peer_device_ids: &[String]) {}
        pub fn sync_peers(&self, _peer_device_ids: &[String]) {}
        pub fn leave(&self) {}
        pub fn set_muted(&self, _muted: bool) {}
        pub fn set_deafened(&self, _deafened: bool) {}
        pub fn toggle_screen_share(&self) {}
        pub fn handle_signal(&self, _from_device_id: &str, _payload: &serde_json::Value) {}
        pub fn supports_media(&self) -> bool {
            false
        }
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
            let ice_json = serde_json::to_string(ice_servers).unwrap_or_else(|_| "[]".into());
            rtc_configure(
                self_device_id,
                &ice_json,
                sig_cb.as_ref().unchecked_ref(),
                stream_cb.as_ref().unchecked_ref(),
            );
            self._closures.push(sig_cb.into_js_value());
            self._closures.push(stream_cb.into_js_value());
        }

        pub fn join(&self, peer_device_ids: &[String]) {
            let json = serde_json::to_string(peer_device_ids).unwrap_or_else(|_| "[]".into());
            rtc_join_voice(&json);
        }

        pub fn sync_peers(&self, peer_device_ids: &[String]) {
            let json = serde_json::to_string(peer_device_ids).unwrap_or_else(|_| "[]".into());
            rtc_sync_peers(&json);
        }

        pub fn leave(&self) {
            rtc_leave_voice();
        }

        pub fn set_muted(&self, muted: bool) {
            rtc_set_muted(muted);
        }

        pub fn set_deafened(&self, deafened: bool) {
            rtc_set_deafened(deafened);
        }

        pub fn toggle_screen_share(&self) {
            rtc_toggle_screen_share();
        }

        pub fn handle_signal(&self, from_device_id: &str, payload: &serde_json::Value) {
            if let Ok(json) = serde_json::to_string(payload) {
                rtc_handle_signal(from_device_id, &json);
            }
        }

        pub fn supports_media(&self) -> bool {
            true
        }
    }
}

pub use imp::{VoiceBridge, open_url, read_clipboard_png};
#[cfg(target_arch = "wasm32")]
pub use imp::pick_web_file;
