use crate::VibenetApp;
use chad::{Config, RedrawMode, wgpu};

chad::android_entry!(
    VibenetApp,
    Config {
        redraw: RedrawMode::OnDemand,
        device_limits: wgpu::Limits {
            max_texture_dimension_2d: 4096,
            ..wgpu::Limits::downlevel_defaults()
        },
        ..Default::default()
    },
    VibenetApp::init_android
);
