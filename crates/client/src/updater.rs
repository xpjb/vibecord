use serde::Deserialize;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashMap;

pub const OFFICIAL_RELEASES_BASE: &str = "https://pburke.dev/vibecord/releases";

#[derive(Clone, Debug, Deserialize)]
struct ReleaseManifest {
    version: String,
    #[cfg(not(target_arch = "wasm32"))]
    #[serde(default)]
    assets: HashMap<String, ReleaseAsset>,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, Deserialize)]
struct ReleaseAsset {
    file: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Debug)]
pub struct UpdateAvailable {
    pub version: String,
    pub download_url: String,
    pub sha256: Option<String>,
    pub size: u64,
    pub can_self_replace: bool,
}

#[derive(Clone, Debug, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Available(UpdateAvailable),
    Downloading {
        version: String,
        pct: u8,
    },
}

#[derive(Debug)]
enum UpdateEvent {
    CheckDone {
        found: Option<UpdateAvailable>,
        #[cfg(not(target_arch = "wasm32"))]
        etag: Option<String>,
        manual: bool,
    },
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    Progress { version: String, pct: u8 },
    #[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
    Failed { info: UpdateAvailable, message: String },
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let parse = |s: &str| -> Option<(u64, u64, u64)> {
        let core = s.trim().trim_start_matches(['v', 'V']);
        let core = core.split(['-', '+']).next().unwrap_or(core);
        let mut parts = core.split('.');
        let maj = parts.next()?.parse().ok()?;
        let min = parts.next()?.parse().ok()?;
        let pat = parts.next().unwrap_or("0").parse().ok()?;
        Some((maj, min, pat))
    };
    match (parse(current), parse(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
fn sidecar_path(exe: &std::path::Path, suffix: &str) -> std::path::PathBuf {
    let mut name = exe
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("vibecord"));
    name.push(suffix);
    exe.with_file_name(name)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::remove_file(sidecar_path(&exe, ".old"));
        let _ = std::fs::remove_file(sidecar_path(&exe, ".new"));
    }
}

#[cfg(any(target_arch = "wasm32", target_os = "android"))]
pub fn cleanup_old_binary() {}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::{
        OFFICIAL_RELEASES_BASE, ReleaseManifest, UpdateAvailable, UpdateEvent, UpdateState,
        is_newer_version,
    };
    use chad::Waker;
    use std::sync::mpsc;

    pub struct Updater {
        waker: Waker,
        state: UpdateState,
        checking: bool,
        etag: Option<String>,
        last_check: Option<web_time::Instant>,
        ev_tx: mpsc::Sender<UpdateEvent>,
        ev_rx: mpsc::Receiver<UpdateEvent>,
    }

    async fn fetch_manifest_if_changed(
        http: &reqwest::Client,
        prev_etag: Option<&str>,
    ) -> (Option<UpdateAvailable>, Option<String>) {
        let manifest_url = format!("{OFFICIAL_RELEASES_BASE}/latest.json");
        let mut req = http.get(&manifest_url);
        if let Some(tag) = prev_etag {
            req = req.header(reqwest::header::IF_NONE_MATCH, tag);
        }
        let Ok(resp) = req.send().await else {
            return (None, prev_etag.map(str::to_owned));
        };
        let next_etag = resp
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| prev_etag.map(str::to_owned));
        if resp.status() == reqwest::StatusCode::NOT_MODIFIED {
            return (None, next_etag);
        }
        if !resp.status().is_success() {
            return (None, next_etag);
        }
        let Ok(manifest) = resp.json::<ReleaseManifest>().await else {
            return (None, next_etag);
        };
        if !is_newer_version(env!("CARGO_PKG_VERSION"), &manifest.version) {
            return (None, next_etag);
        }
        let asset_key = if cfg!(target_os = "windows") {
            "windows-x86_64"
        } else if cfg!(target_os = "android") {
            "android-arm64"
        } else {
            "linux-x86_64"
        };
        let asset = manifest.assets.get(asset_key);
        let download_url = asset
            .map(|a| format!("{OFFICIAL_RELEASES_BASE}/{}", a.file))
            .unwrap_or_else(|| OFFICIAL_RELEASES_BASE.to_owned());
        let sha256 = asset
            .map(|a| a.sha256.trim().to_owned())
            .filter(|s| !s.is_empty());
        let size = asset.map_or(0, |a| a.size);

        #[cfg(not(target_os = "android"))]
        let can_self_replace = asset.is_some()
            && sha256.is_some()
            && std::env::current_exe().ok().is_some_and(|exe| {
                let probe = super::sidecar_path(&exe, ".probe");
                let ok = std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&probe)
                    .is_ok();
                let _ = std::fs::remove_file(&probe);
                ok
            });
        #[cfg(target_os = "android")]
        let can_self_replace = false;

        (
            Some(UpdateAvailable {
                version: manifest.version,
                download_url,
                sha256,
                size,
                can_self_replace,
            }),
            next_etag,
        )
    }

    impl Updater {
        pub fn new(waker: Waker) -> Self {
            let (ev_tx, ev_rx) = mpsc::channel();
            #[cfg(not(target_os = "android"))]
            {
                let bg_tx = ev_tx.clone();
                let bg_waker = waker.clone();
                let _ = std::thread::Builder::new()
                    .name("vibecord-update-watch".into())
                    .spawn(move || {
                        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                        else {
                            return;
                        };
                        let Ok(http) = reqwest::Client::builder()
                            .timeout(std::time::Duration::from_secs(12))
                            .build()
                        else {
                            return;
                        };
                        let mut etag: Option<String> = None;
                        loop {
                            std::thread::sleep(std::time::Duration::from_secs(300));
                            let (found, next_etag) =
                                rt.block_on(fetch_manifest_if_changed(&http, etag.as_deref()));
                            etag = next_etag;
                            if let Some(info) = found {
                                let _ = bg_tx.send(UpdateEvent::CheckDone {
                                    found: Some(info),
                                    etag: etag.clone(),
                                    manual: false,
                                });
                                bg_waker.wake();
                                break;
                            }
                        }
                    });
            }
            Self {
                waker,
                state: UpdateState::Idle,
                checking: false,
                etag: None,
                last_check: None,
                ev_tx,
                ev_rx,
            }
        }

        pub fn state(&self) -> &UpdateState {
            &self.state
        }

        pub fn check_now(&mut self) {
            self.start_check(false);
        }

        pub fn check_manual(&mut self) {
            self.start_check(true);
        }

        pub fn check_if_stale(&mut self, min_age_secs: u64) {
            if self
                .last_check
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(min_age_secs))
            {
                return;
            }
            self.start_check(false);
        }

        fn start_check(&mut self, manual: bool) {
            if self.checking || !matches!(self.state, UpdateState::Idle) {
                return;
            }
            self.checking = true;
            self.last_check = Some(web_time::Instant::now());
            let prev_etag = if manual { None } else { self.etag.clone() };
            let tx = self.ev_tx.clone();
            let waker = self.waker.clone();
            let _ = std::thread::Builder::new()
                .name("vibecord-update-check".into())
                .spawn(move || {
                    let (found, etag) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .ok()
                        .and_then(|rt| {
                            let http = reqwest::Client::builder()
                                .timeout(std::time::Duration::from_secs(12))
                                .build()
                                .ok()?;
                            Some(rt.block_on(fetch_manifest_if_changed(&http, prev_etag.as_deref())))
                        })
                        .unwrap_or((None, prev_etag));
                    let _ = tx.send(UpdateEvent::CheckDone {
                        found,
                        etag,
                        manual,
                    });
                    waker.wake();
                });
        }

        pub fn trigger(&mut self) -> Option<String> {
            let UpdateState::Available(info) = self.state.clone() else {
                return None;
            };
            #[cfg(target_os = "android")]
            {
                crate::platform::open_url(&info.download_url);
                return Some(format!("Downloading Vibecord v{}...", info.version));
            }
            #[cfg(not(target_os = "android"))]
            {
                if !info.can_self_replace {
                    crate::platform::open_url(OFFICIAL_RELEASES_BASE);
                    return Some("Opened releases page (app folder is read-only)".into());
                }
                self.state = UpdateState::Downloading {
                    version: info.version.clone(),
                    pct: 0,
                };
                let tx = self.ev_tx.clone();
                let waker = self.waker.clone();
                let _ = std::thread::Builder::new()
                    .name("vibecord-update-install".into())
                    .spawn(move || {
                        use sha2::{Digest, Sha256};
                        use std::io::Write;

                        let run = || -> Result<(), String> {
                            let exe = std::env::current_exe()
                                .map_err(|e| format!("Cannot locate executable: {e}"))?;
                            let new_path = super::sidecar_path(&exe, ".new");
                            let expected_sha = info
                                .sha256
                                .as_deref()
                                .ok_or_else(|| "Release manifest missing SHA-256 checksum".to_owned())?;

                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .map_err(|e| format!("Runtime init failed: {e}"))?;

                            let dl_result: Result<(), String> = rt.block_on(async {
                                let http = reqwest::Client::builder()
                                    .timeout(std::time::Duration::from_secs(180))
                                    .build()
                                    .map_err(|e| format!("HTTP client error: {e}"))?;
                                let mut resp = http
                                    .get(&info.download_url)
                                    .send()
                                    .await
                                    .map_err(|e| format!("Update download failed: {e}"))?;
                                if !resp.status().is_success() {
                                    return Err(format!(
                                        "Update server returned HTTP {}",
                                        resp.status().as_u16()
                                    ));
                                }
                                let total = if info.size > 0 {
                                    info.size
                                } else {
                                    resp.content_length().unwrap_or(0)
                                };
                                let mut file = std::fs::File::create(&new_path)
                                    .map_err(|e| format!("Cannot write {}: {e}", new_path.display()))?;
                                let mut hasher = Sha256::new();
                                let mut received: u64 = 0;
                                let mut last_pct: u8 = 0;
                                while let Some(chunk) = resp
                                    .chunk()
                                    .await
                                    .map_err(|e| format!("Download interrupted: {e}"))?
                                {
                                    file.write_all(&chunk)
                                        .map_err(|e| format!("Disk write error: {e}"))?;
                                    hasher.update(&chunk);
                                    received = received.saturating_add(chunk.len() as u64);
                                    if total > 0 {
                                        let pct = ((received * 100) / total).min(99) as u8;
                                        if pct >= last_pct.saturating_add(2) {
                                            last_pct = pct;
                                            let _ = tx.send(UpdateEvent::Progress {
                                                version: info.version.clone(),
                                                pct,
                                            });
                                            waker.wake();
                                        }
                                    }
                                }
                                file.flush().map_err(|e| format!("Flush error: {e}"))?;
                                drop(file);

                                let digest = hasher.finalize();
                                let mut got_hex = String::with_capacity(64);
                                for b in digest {
                                    use std::fmt::Write as _;
                                    let _ = write!(&mut got_hex, "{b:02x}");
                                }
                                if !got_hex.eq_ignore_ascii_case(expected_sha) {
                                    return Err("Update checksum mismatch — aborted".into());
                                }
                                Ok(())
                            });

                            if let Err(err) = dl_result {
                                let _ = std::fs::remove_file(&new_path);
                                return Err(err);
                            }

                            #[cfg(unix)]
                            {
                                use std::os::unix::fs::PermissionsExt;
                                let _ = std::fs::set_permissions(
                                    &new_path,
                                    std::fs::Permissions::from_mode(0o755),
                                );
                                std::fs::rename(&new_path, &exe)
                                    .map_err(|e| format!("Failed replacing executable: {e}"))?;
                            }

                            #[cfg(windows)]
                            {
                                let old_path = super::sidecar_path(&exe, ".old");
                                let _ = std::fs::remove_file(&old_path);
                                std::fs::rename(&exe, &old_path)
                                    .map_err(|e| format!("Failed staging old executable: {e}"))?;
                                if let Err(e) = std::fs::rename(&new_path, &exe) {
                                    let _ = std::fs::rename(&old_path, &exe);
                                    return Err(format!("Failed installing new executable: {e}"));
                                }
                            }

                            std::process::Command::new(&exe)
                                .spawn()
                                .map_err(|e| format!("Updated binary saved, but relaunch failed: {e}"))?;
                            std::process::exit(0);
                        };

                        if let Err(message) = run() {
                            let _ = tx.send(UpdateEvent::Failed { info, message });
                            waker.wake();
                        }
                    });
                None
            }
        }

        pub fn poll(&mut self) -> (bool, Option<String>) {
            let mut changed = false;
            let mut toast = None;
            while let Ok(ev) = self.ev_rx.try_recv() {
                changed = true;
                match ev {
                    UpdateEvent::CheckDone {
                        found,
                        etag,
                        manual,
                    } => {
                        self.checking = false;
                        if etag.is_some() {
                            self.etag = etag;
                        }
                        if let Some(info) = found {
                            self.state = UpdateState::Available(info);
                        } else if manual {
                            toast = Some(format!("Up to date (v{})", env!("CARGO_PKG_VERSION")));
                        }
                    }
                    #[cfg(not(target_os = "android"))]
                    UpdateEvent::Progress { version, pct } => {
                        self.state = UpdateState::Downloading { version, pct };
                    }
                    #[cfg(not(target_os = "android"))]
                    UpdateEvent::Failed { info, message } => {
                        self.state = UpdateState::Available(info);
                        toast = Some(message);
                    }
                }
            }
            (changed, toast)
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{ReleaseManifest, UpdateAvailable, UpdateEvent, UpdateState, is_newer_version};
    use chad::Waker;
    use std::{cell::RefCell, rc::Rc};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    pub struct Updater {
        waker: Waker,
        state: UpdateState,
        checking: bool,
        last_check: Option<web_time::Instant>,
        events: Rc<RefCell<Vec<UpdateEvent>>>,
    }

    impl Updater {
        pub fn new(waker: Waker) -> Self {
            Self {
                waker,
                state: UpdateState::Idle,
                checking: false,
                last_check: None,
                events: Rc::new(RefCell::new(Vec::new())),
            }
        }

        pub fn state(&self) -> &UpdateState {
            &self.state
        }

        pub fn check_now(&mut self) {
            self.start_check(false);
        }

        pub fn check_manual(&mut self) {
            self.start_check(true);
        }

        pub fn check_if_stale(&mut self, min_age_secs: u64) {
            if self
                .last_check
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(min_age_secs))
            {
                return;
            }
            self.start_check(false);
        }

        fn start_check(&mut self, manual: bool) {
            if self.checking || !matches!(self.state, UpdateState::Idle) {
                return;
            }
            self.checking = true;
            self.last_check = Some(web_time::Instant::now());
            let events = self.events.clone();
            let waker = self.waker.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let found = async {
                    let window = web_sys::window()?;
                    let resp_val = JsFuture::from(window.fetch_with_str("./releases/latest.json"))
                        .await
                        .ok()?;
                    let resp = resp_val.dyn_into::<web_sys::Response>().ok()?;
                    if !resp.ok() {
                        return None;
                    }
                    let text_val = JsFuture::from(resp.text().ok()?).await.ok()?;
                    let text = text_val.as_string()?;
                    let manifest = serde_json::from_str::<ReleaseManifest>(&text).ok()?;
                    if !is_newer_version(env!("CARGO_PKG_VERSION"), &manifest.version) {
                        return None;
                    }
                    Some(UpdateAvailable {
                        version: manifest.version,
                        download_url: String::new(),
                        sha256: None,
                        size: 0,
                        can_self_replace: false,
                    })
                }
                .await;
                events.borrow_mut().push(UpdateEvent::CheckDone {
                    found,
                    manual,
                });
                waker.wake();
            });
        }

        pub fn trigger(&mut self) -> Option<String> {
            if matches!(self.state, UpdateState::Available(_)) {
                if let Some(window) = web_sys::window() {
                    let _ = window.location().reload();
                }
            }
            None
        }

        pub fn poll(&mut self) -> (bool, Option<String>) {
            let mut changed = false;
            let mut toast = None;
            for ev in self.events.borrow_mut().drain(..) {
                changed = true;
                let UpdateEvent::CheckDone { found, manual, .. } = ev;
                self.checking = false;
                if let Some(info) = found {
                    self.state = UpdateState::Available(info);
                } else if manual {
                    toast = Some(format!("Up to date (v{})", env!("CARGO_PKG_VERSION")));
                }
            }
            (changed, toast)
        }
    }
}

pub use imp::Updater;

#[cfg(test)]
mod tests {
    use super::is_newer_version;

    #[test]
    fn semver_comparison_handles_prefixes_and_prereleases() {
        assert!(is_newer_version("0.4.8", "0.4.9"));
        assert!(is_newer_version("0.4.9", "0.5.0"));
        assert!(is_newer_version("0.4.9", "v1.0.0"));
        assert!(!is_newer_version("0.4.9", "0.4.9"));
        assert!(!is_newer_version("0.4.9", "0.4.8"));
        assert!(!is_newer_version("0.4.9", "not-a-version"));
    }
}
