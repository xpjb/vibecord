#[cfg(target_os = "android")]
mod android;
pub mod app;
pub mod editor;
pub mod icons;
pub mod net;
pub mod platform;
pub mod render;
pub mod scroll;
pub mod storage;
pub mod translate;
pub mod ui;
pub mod updater;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod video;
#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub mod voice;

pub use app::VibecordApp;
pub use render::FontPack;

#[cfg(not(target_os = "android"))]
use chad::{Config, RedrawMode};

#[cfg(not(any(target_arch = "wasm32", target_os = "android")))]
pub fn run_native() -> Result<(), String> {
    updater::cleanup_old_binary();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let icon = image::load_from_memory(include_bytes!("../../../assets/icon-64.png"))
        .ok()
        .map(|img| {
            let rgba = img.to_rgba8();
            let (width, height) = rgba.dimensions();
            chad::AppIcon {
                rgba: rgba.into_raw(),
                width,
                height,
            }
        });
    let cfg = Config {
        title: "Vibecord".into(),
        size: (1220, 780),
        redraw: RedrawMode::OnDemand,
        icon,
        ..Default::default()
    };
    chad::run(cfg, |ctx| {
        let fonts = FontPack::load_native()?;
        VibecordApp::new(ctx, fonts)
    })
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub fn start_web(
    sans: Vec<u8>,
    bold: Vec<u8>,
    italic: Vec<u8>,
    mono: Vec<u8>,
    emoji: Vec<u8>,
) -> Result<(), String> {
    use sanscale::FontData;
    use std::sync::Arc;

    let fonts = FontPack {
        sans: Arc::new(sans) as FontData,
        sans_bold: Arc::new(bold) as FontData,
        sans_italic: Arc::new(italic) as FontData,
        mono: Arc::new(mono) as FontData,
        emoji: (!emoji.is_empty()).then(|| Arc::new(emoji) as FontData),
        fallbacks: Vec::new(),
    };
    let mut fonts_opt = Some(fonts);
    let cfg = Config {
        title: "Vibecord".into(),
        size: (1280, 800),
        redraw: RedrawMode::OnDemand,
        ..Default::default()
    };
    chad::run(cfg, move |ctx| {
        let f = fonts_opt.take().ok_or("fonts already consumed")?;
        VibecordApp::new(ctx, f)
    })
}
