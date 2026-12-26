use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ServerProfile {
    pub name: String,
    pub url: String,
    pub access_token: String,
    pub member_id: String,
    pub handle: String,
}

fn default_scale() -> f32 {
    1.0
}

fn default_translate_base_url() -> String {
    "https://openrouter.ai/api/v1".into()
}

fn default_translate_model() -> String {
    "qwen/qwen3.8-flash".into()
}

fn default_translate_target() -> String {
    "Simplified Chinese".into()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TranslateConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_translate_base_url")]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_translate_model")]
    pub model: String,
    #[serde(default = "default_translate_target")]
    pub target_lang: String,
    #[serde(default)]
    pub custom_headers: String,
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            base_url: default_translate_base_url(),
            api_key: String::new(),
            model: default_translate_model(),
            target_lang: default_translate_target(),
            custom_headers: String::new(),
        }
    }
}

impl TranslateConfig {
    pub fn is_configured(&self) -> bool {
        !self.base_url.trim().is_empty() && !self.model.trim().is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientStore {
    pub active: usize,
    pub profiles: Vec<ServerProfile>,
    #[serde(default = "default_scale")]
    pub ui_scale: f32,
    #[serde(default = "default_scale")]
    pub chat_text_scale: f32,
    #[serde(default)]
    pub translate: TranslateConfig,
}

impl Default for ClientStore {
    fn default() -> Self {
        Self {
            active: 0,
            profiles: Vec::new(),
            ui_scale: 1.0,
            chat_text_scale: 1.0,
            translate: TranslateConfig::default(),
        }
    }
}

impl ClientStore {
    pub fn clamped_ui_scale(&self) -> f32 {
        if self.ui_scale.is_finite() {
            self.ui_scale.clamp(0.65, 2.0)
        } else {
            1.0
        }
    }

    pub fn clamped_chat_text_scale(&self) -> f32 {
        if self.chat_text_scale.is_finite() {
            self.chat_text_scale.clamp(0.65, 2.2)
        } else {
            1.0
        }
    }
    pub fn active_profile(&self) -> Option<&ServerProfile> {
        self.profiles.get(self.active)
    }

    pub fn profile_index_for_url(&self, url: &str) -> Option<usize> {
        let needle = url.trim().trim_end_matches('/');
        self.profiles
            .iter()
            .position(|p| p.url.trim().trim_end_matches('/') == needle)
    }

    pub fn upsert_profile(&mut self, profile: ServerProfile) {
        let key = profile.url.trim().trim_end_matches('/').to_owned();
        if let Some(idx) = self
            .profiles
            .iter()
            .position(|p| p.url.trim().trim_end_matches('/') == key)
        {
            self.profiles[idx] = profile;
            self.active = idx;
        } else {
            self.profiles.push(profile);
            self.active = self.profiles.len() - 1;
        }
        self.save();
    }

    pub fn remove_active(&mut self) {
        if self.active < self.profiles.len() {
            self.profiles.remove(self.active);
            if self.active >= self.profiles.len() && !self.profiles.is_empty() {
                self.active = self.profiles.len() - 1;
            }
            self.save();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::ClientStore;
    use std::{env, fs, path::PathBuf};
    #[cfg(target_os = "android")]
    use std::sync::OnceLock;

    #[cfg(target_os = "android")]
    static ANDROID_FILES_DIR: OnceLock<PathBuf> = OnceLock::new();

    #[cfg(target_os = "android")]
    pub fn set_android_files_dir(dir: PathBuf) {
        let _ = ANDROID_FILES_DIR.set(dir);
    }

    fn config_path() -> PathBuf {
        if let Ok(path) = env::var("VIBECORD_CONFIG").or_else(|_| env::var("VIBENET_CONFIG")) {
            return PathBuf::from(path);
        }
        #[cfg(target_os = "android")]
        if let Some(dir) = ANDROID_FILES_DIR.get() {
            return dir.join("profiles.json");
        }
        let base = env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|_| env::var("HOME").map(|h| PathBuf::from(h).join(".config")))
            .or_else(|_| env::var("APPDATA").map(PathBuf::from))
            .unwrap_or_else(|_| PathBuf::from("."));
        let new_path = base.join("vibecord").join("profiles.json");
        if new_path.exists() {
            return new_path;
        }
        let legacy = base.join("vibenet").join("profiles.json");
        if legacy.exists() {
            return legacy;
        }
        new_path
    }

    pub fn translate_cache_path() -> PathBuf {
        config_path()
            .parent()
            .map(|p| p.join("translate_cache.json"))
            .unwrap_or_else(|| PathBuf::from("translate_cache.json"))
    }

    impl ClientStore {
        pub fn load() -> Self {
            let path = config_path();
            let Ok(text) = fs::read_to_string(path) else {
                return Self::default();
            };
            serde_json::from_str(&text).unwrap_or_default()
        }

        pub fn save(&self) {
            let path = config_path();
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = fs::write(path, json);
            }
        }
    }

    pub fn initial_web_origin() -> Option<String> {
        None
    }

    pub fn initial_web_invite() -> Option<String> {
        None
    }

    pub fn clear_web_invite_hash() {}

    #[cfg(not(target_os = "android"))]
    fn clipboard_handle() -> &'static std::sync::Mutex<Option<arboard::Clipboard>> {
        static CLIP: std::sync::OnceLock<std::sync::Mutex<Option<arboard::Clipboard>>> =
            std::sync::OnceLock::new();
        CLIP.get_or_init(|| std::sync::Mutex::new(arboard::Clipboard::new().ok()))
    }

    pub fn copy_to_clipboard(text: &str) {
        #[cfg(not(target_os = "android"))]
        if let Ok(mut guard) = clipboard_handle().lock() {
            if guard.is_none() {
                *guard = arboard::Clipboard::new().ok();
            }
            if let Some(cb) = guard.as_mut()
                && cb.set_text(text.to_owned()).is_ok()
            {
                return;
            }
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
        {
            use std::io::Write;
            let try_cmd = |prog: &str, args: &[&str]| -> bool {
                let Ok(mut child) = std::process::Command::new(prog)
                    .args(args)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                else {
                    return false;
                };
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                child.wait().is_ok_and(|s| s.success())
            };
            if env::var_os("WAYLAND_DISPLAY").is_some() && try_cmd("wl-copy", &[]) {
                return;
            }
            let _ = try_cmd("xclip", &["-selection", "clipboard"]);
        }
        #[cfg(target_os = "android")]
        crate::android::copy_to_clipboard(text);
    }

    pub fn read_from_clipboard() -> Option<String> {
        #[cfg(not(target_os = "android"))]
        {
            if let Ok(mut guard) = clipboard_handle().lock() {
                if guard.is_none() {
                    *guard = arboard::Clipboard::new().ok();
                }
                if let Some(cb) = guard.as_mut()
                    && let Ok(text) = cb.get_text()
                    && !text.is_empty()
                {
                    return Some(text);
                }
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let try_read = |prog: &str, args: &[&str]| -> Option<String> {
                    let out = std::process::Command::new(prog).args(args).output().ok()?;
                    (out.status.success() && !out.stdout.is_empty())
                        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
                };
                if env::var_os("WAYLAND_DISPLAY").is_some()
                    && let Some(s) = try_read("wl-paste", &["--no-newline", "--type", "text/plain"])
                        .or_else(|| try_read("wl-paste", &["--no-newline"]))
                {
                    return Some(s);
                }
                if let Some(s) = try_read("xclip", &["-o", "-selection", "clipboard"]) {
                    return Some(s);
                }
            }
            None
        }
        #[cfg(target_os = "android")]
        {
            crate::android::read_from_clipboard()
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::ClientStore;

    const STORAGE_KEY: &str = "vibecord_store_v1";
    const LEGACY_STORAGE_KEY: &str = "vibenet_store_v1";

    impl ClientStore {
        pub fn load() -> Self {
            let Some(window) = web_sys::window() else {
                return Self::default();
            };
            let Ok(Some(storage)) = window.local_storage() else {
                return Self::default();
            };
            let raw = storage
                .get_item(STORAGE_KEY)
                .ok()
                .flatten()
                .or_else(|| storage.get_item(LEGACY_STORAGE_KEY).ok().flatten());
            let Some(raw) = raw else {
                return Self::default();
            };
            serde_json::from_str(&raw).unwrap_or_default()
        }

        pub fn save(&self) {
            let Some(window) = web_sys::window() else {
                return;
            };
            let Ok(Some(storage)) = window.local_storage() else {
                return;
            };
            if let Ok(raw) = serde_json::to_string(self) {
                let _ = storage.set_item(STORAGE_KEY, &raw);
            }
        }
    }

    pub fn initial_web_origin() -> Option<String> {
        let loc = web_sys::window()?.location();
        let origin = loc.origin().ok()?;
        let path = loc.pathname().ok().unwrap_or_default();
        let trimmed = path.trim_end_matches('/');
        let base_path = trimmed.strip_suffix("/index.html").unwrap_or(trimmed);
        if base_path.is_empty() {
            Some(origin)
        } else {
            Some(format!("{origin}{base_path}"))
        }
    }

    pub fn initial_web_invite() -> Option<String> {
        let hash = web_sys::window()?.location().hash().ok()?;
        let code = hash.trim_start_matches('#').strip_prefix("invite=")?;
        if code.is_empty() {
            None
        } else {
            Some(code.to_owned())
        }
    }

    pub fn clear_web_invite_hash() {
        let Some(window) = web_sys::window() else {
            return;
        };
        let loc = window.location();
        let Ok(hash) = loc.hash() else {
            return;
        };
        if !hash.starts_with("#invite=") {
            return;
        }
        let path = loc.pathname().unwrap_or_else(|_| "/".into());
        let search = loc.search().unwrap_or_default();
        let next = format!("{path}{search}");
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&next));
        }
    }

    pub fn copy_to_clipboard(text: &str) {
        if let Some(window) = web_sys::window() {
            let clipboard = window.navigator().clipboard();
            let _ = clipboard.write_text(text);
        }
    }

    pub fn read_from_clipboard() -> Option<String> {
        None
    }
}

pub use imp::{
    clear_web_invite_hash, copy_to_clipboard, initial_web_invite, initial_web_origin,
    read_from_clipboard,
};
#[cfg(not(target_arch = "wasm32"))]
pub use imp::translate_cache_path;
#[cfg(target_os = "android")]
pub use imp::set_android_files_dir;
