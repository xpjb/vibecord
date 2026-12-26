use crate::icons::Icon;
use barkdown::{Document, Faces, Preview, Scene, Theme};
use chad::{Ctx, wgpu};
use sanscale::{
    Align, AntialiasMode, Color, Draw, FontChainHandle, FontData, Rect, Style, TextQuality,
    TextService, Vec2,
};
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use wgpu::util::DeviceExt;

pub fn color(hex: u32) -> Color {
    color_alpha(hex, 1.0)
}

pub fn color_alpha(hex: u32, alpha: f32) -> Color {
    let channel = |n: u32| {
        let x = n as f32 / 255.0;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    Color([
        channel((hex >> 16) & 255),
        channel((hex >> 8) & 255),
        channel(hex & 255),
        alpha,
    ])
}

pub fn contains(r: Rect, p: Vec2) -> bool {
    r.width > 0.0
        && r.height > 0.0
        && p.x >= r.x
        && p.y >= r.y
        && p.x <= r.x + r.width
        && p.y <= r.y + r.height
}

pub fn intersect(a: Rect, b: Rect) -> Rect {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    Rect::new(
        x,
        y,
        (a.x + a.width).min(b.x + b.width).max(x) - x,
        (a.y + a.height).min(b.y + b.height).max(y) - y,
    )
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadVertex {
    position: [f32; 2],
    color: [f32; 4],
    local: [f32; 2],
    half_size: [f32; 2],
    corners: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ImageVertex {
    position: [f32; 2],
    uv: [f32; 2],
    local: [f32; 2],
    half_size: [f32; 2],
    corners: [f32; 4],
}

struct Shape {
    rect: Rect,
    clip: Rect,
    color: Color,
    corners: [f32; 4],
}

pub struct ImageDraw {
    pub id: String,
    pub rect: Rect,
    pub clip: Rect,
    pub uv: [f32; 4],
    pub corners: [f32; 4],
    pub rot_turns: u8,
}

#[derive(Default)]
pub struct Layer {
    rects: Vec<Shape>,
    boundaries: Vec<(usize, usize, usize, usize)>,
    pub draws: Vec<Draw>,
    pub images: Vec<ImageDraw>,
    pub icons: Vec<(Icon, u32, Rect, Rect)>,
}

impl Layer {
    pub fn above(&mut self) {
        let end = (
            self.rects.len(),
            self.draws.len(),
            self.images.len(),
            self.icons.len(),
        );
        if end != (0, 0, 0, 0) && self.boundaries.last() != Some(&end) {
            self.boundaries.push(end);
        }
    }

    pub fn rect(&mut self, rect: Rect, color: Color, clip: Rect) {
        self.rounded(rect, [0.0; 4], color, clip);
    }

    pub fn rounded(&mut self, rect: Rect, corners: [f32; 4], color: Color, clip: Rect) {
        if rect.width <= 0.0 || rect.height <= 0.0 || intersect(rect, clip).width <= 0.0 || intersect(rect, clip).height <= 0.0 {
            return;
        }
        self.rects.push(Shape {
            rect,
            clip,
            color,
            corners,
        });
    }

    pub fn image(&mut self, id: String, rect: Rect, clip: Rect) {
        self.image_sub(id, rect, [0.0, 0.0, 1.0, 1.0], [0.0; 4], 0, clip);
    }

    pub fn image_rounded(&mut self, id: String, rect: Rect, corners: [f32; 4], clip: Rect) {
        self.image_sub(id, rect, [0.0, 0.0, 1.0, 1.0], corners, 0, clip);
    }

    pub fn image_cover(
        &mut self,
        id: String,
        rect: Rect,
        img_size: (u32, u32),
        corners: [f32; 4],
        clip: Rect,
    ) {
        if rect.width <= 0.0 || rect.height <= 0.0 || img_size.0 == 0 || img_size.1 == 0 {
            return;
        }
        let dst_aspect = rect.width / rect.height;
        let src_aspect = img_size.0 as f32 / img_size.1 as f32;
        let uv = if src_aspect > dst_aspect {
            let frac = (dst_aspect / src_aspect).clamp(0.0, 1.0);
            let pad = (1.0 - frac) * 0.5;
            [pad, 0.0, 1.0 - pad, 1.0]
        } else {
            let frac = (src_aspect / dst_aspect).clamp(0.0, 1.0);
            let pad = (1.0 - frac) * 0.5;
            [0.0, pad, 1.0, 1.0 - pad]
        };
        self.image_sub(id, rect, uv, corners, 0, clip);
    }

    pub fn image_contain(
        &mut self,
        id: String,
        rect: Rect,
        img_size: (u32, u32),
        corners: [f32; 4],
        clip: Rect,
    ) {
        if rect.width <= 0.0 || rect.height <= 0.0 || img_size.0 == 0 || img_size.1 == 0 {
            return;
        }
        let scale = (rect.width / img_size.0 as f32).min(rect.height / img_size.1 as f32);
        let dw = (img_size.0 as f32 * scale).max(1.0);
        let dh = (img_size.1 as f32 * scale).max(1.0);
        let dst = Rect::new(
            rect.x + (rect.width - dw) * 0.5,
            rect.y + (rect.height - dh) * 0.5,
            dw,
            dh,
        );
        self.image_rounded(id, dst, corners, clip);
    }

    pub fn image_sub(
        &mut self,
        id: String,
        rect: Rect,
        uv: [f32; 4],
        corners: [f32; 4],
        rot_turns: u8,
        clip: Rect,
    ) {
        if rect.width > 0.0
            && rect.height > 0.0
            && intersect(rect, clip).width > 0.0
            && intersect(rect, clip).height > 0.0
        {
            self.images.push(ImageDraw {
                id,
                rect,
                clip,
                uv,
                corners,
                rot_turns: rot_turns & 3,
            });
        }
    }

    pub fn icon(&mut self, icon: Icon, hex_color: u32, rect: Rect, clip: Rect) {
        if intersect(rect, clip).width > 0.0 && intersect(rect, clip).height > 0.0 {
            self.icons.push((icon, hex_color, rect, clip));
        }
    }
}

pub struct FontPack {
    pub sans: FontData,
    pub sans_bold: FontData,
    pub sans_italic: FontData,
    pub mono: FontData,
    pub emoji: Option<FontData>,
    pub fallbacks: Vec<(FontData, u32)>,
}

impl FontPack {
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_native() -> Result<Self, String> {
        let first_file = |paths: &[std::path::PathBuf]| -> Option<FontData> {
            paths
                .iter()
                .find_map(|p| sanscale::read_font_file(p).ok())
        };

        let (mut sans, mut sans_bold, mut sans_italic, mut mono) = {
            #[cfg(windows)]
            {
                let root = std::path::PathBuf::from(
                    std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
                )
                .join("Fonts");
                (
                    first_file(&[root.join("segoeui.ttf"), root.join("arial.ttf")]),
                    first_file(&[root.join("segoeuib.ttf"), root.join("arialbd.ttf")]),
                    first_file(&[root.join("segoeuii.ttf"), root.join("ariali.ttf")]),
                    first_file(&[
                        root.join("consola.ttf"),
                        root.join("lucon.ttf"),
                        root.join("cour.ttf"),
                    ]),
                )
            }
            #[cfg(target_os = "android")]
            {
                (
                    first_file(&[
                        "/system/fonts/Roboto-Regular.ttf".into(),
                        "/system/fonts/RobotoStatic-Regular.ttf".into(),
                        "/system/fonts/NotoSans-Regular.ttf".into(),
                        "/system/fonts/DroidSans.ttf".into(),
                    ]),
                    first_file(&[
                        "/system/fonts/Roboto-Bold.ttf".into(),
                        "/system/fonts/RobotoStatic-Bold.ttf".into(),
                    ]),
                    first_file(&[
                        "/system/fonts/Roboto-Italic.ttf".into(),
                        "/system/fonts/RobotoStatic-Italic.ttf".into(),
                    ]),
                    first_file(&[
                        "/system/fonts/DroidSansMono.ttf".into(),
                        "/system/fonts/CutiveMono.ttf".into(),
                    ]),
                )
            }
            #[cfg(not(any(windows, target_os = "android")))]
            {
                (
                    first_file(&[
                        "/usr/share/fonts/noto/NotoSans-Regular.ttf".into(),
                        "/usr/share/fonts/TTF/DejaVuSans.ttf".into(),
                        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf".into(),
                    ]),
                    first_file(&[
                        "/usr/share/fonts/noto/NotoSans-Bold.ttf".into(),
                        "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf".into(),
                        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".into(),
                    ]),
                    first_file(&[
                        "/usr/share/fonts/noto/NotoSans-Italic.ttf".into(),
                        "/usr/share/fonts/TTF/DejaVuSans-Oblique.ttf".into(),
                        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Oblique.ttf".into(),
                    ]),
                    first_file(&[
                        "/usr/share/fonts/TTF/DejaVuSansMono.ttf".into(),
                        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf".into(),
                        "/usr/share/fonts/noto/NotoSansMono-Regular.ttf".into(),
                    ]),
                )
            }
        };

        if sans.is_none() || sans_bold.is_none() || sans_italic.is_none() || mono.is_none() {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            #[cfg(target_os = "android")]
            if db.is_empty() {
                db.load_fonts_dir("/system/fonts");
            }
            let pick = |family: fontdb::Family<'_>, weight: fontdb::Weight, style: fontdb::Style| {
                let id = db.query(&fontdb::Query {
                    families: &[family],
                    weight,
                    style,
                    stretch: fontdb::Stretch::Normal,
                })?;
                let face = db.face(id)?;
                match &face.source {
                    fontdb::Source::Binary(data) => {
                        let bytes: Vec<u8> = data.as_ref().as_ref().to_vec();
                        Some(Arc::new(bytes) as FontData)
                    }
                    fontdb::Source::File(path) => sanscale::read_font_file(path).ok(),
                    fontdb::Source::SharedFile(path, _) => sanscale::read_font_file(path).ok(),
                }
            };
            if sans.is_none() {
                sans = pick(
                    fontdb::Family::SansSerif,
                    fontdb::Weight::NORMAL,
                    fontdb::Style::Normal,
                );
            }
            if sans_bold.is_none() {
                sans_bold = pick(
                    fontdb::Family::SansSerif,
                    fontdb::Weight::BOLD,
                    fontdb::Style::Normal,
                );
            }
            if sans_italic.is_none() {
                sans_italic = pick(
                    fontdb::Family::SansSerif,
                    fontdb::Weight::NORMAL,
                    fontdb::Style::Italic,
                );
            }
            if mono.is_none() {
                mono = pick(
                    fontdb::Family::Monospace,
                    fontdb::Weight::NORMAL,
                    fontdb::Style::Normal,
                );
            }
        }

        let sans = sans.ok_or("no sans-serif font found on system")?;
        let sans_bold = sans_bold.unwrap_or_else(|| sans.clone());
        let sans_italic = sans_italic.unwrap_or_else(|| sans.clone());
        let mono = mono.unwrap_or_else(|| sans.clone());
        let emoji = {
            #[cfg(windows)]
            {
                let root = std::path::PathBuf::from(
                    std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
                )
                .join("Fonts");
                sanscale::read_font_file(root.join("seguiemj.ttf")).ok()
            }
            #[cfg(target_os = "android")]
            {
                sanscale::read_font_file("/system/fonts/NotoColorEmoji.ttf").ok()
            }
            #[cfg(not(any(windows, target_os = "android")))]
            {
                sanscale::read_font_file("/usr/share/fonts/noto/NotoColorEmoji.ttf")
                    .or_else(|_| sanscale::read_font_file("assets/fonts/emoji.ttf"))
                    .ok()
            }
        };

        let mut fallbacks: Vec<(FontData, u32)> = Vec::new();
        let mut seen_paths: std::collections::HashSet<(std::path::PathBuf, u32)> =
            std::collections::HashSet::new();
        let mut push_path = |path: std::path::PathBuf, index: u32| {
            if seen_paths.contains(&(path.clone(), index)) {
                return;
            }
            if let Ok(data) = sanscale::read_font_file(&path) {
                seen_paths.insert((path, index));
                fallbacks.push((data, index));
            }
        };
        #[cfg(windows)]
        {
            let root = std::path::PathBuf::from(
                std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("Fonts");
            for name in [
                "msyh.ttc",
                "simsun.ttc",
                "msjh.ttc",
                "YuGothR.ttc",
                "meiryo.ttc",
                "malgun.ttf",
                "seguisym.ttf",
                "arial.ttf",
            ] {
                push_path(root.join(name), 0);
            }
        }
        #[cfg(target_os = "android")]
        {
            for path in [
                "/system/fonts/NotoSansCJK-Regular.ttc",
                "/system/fonts/NotoSansSC-Regular.otf",
                "/system/fonts/NotoSansTC-Regular.otf",
                "/system/fonts/NotoSansJP-Regular.otf",
                "/system/fonts/NotoSansKR-Regular.otf",
                "/system/fonts/DroidSansFallback.ttf",
                "/system/fonts/NotoSansArabic-Regular.ttf",
                "/system/fonts/NotoSansDevanagari-Regular.ttf",
                "/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf",
                "/system/fonts/NotoSansSymbols-Regular-Subsetted2.ttf",
            ] {
                push_path(std::path::PathBuf::from(path), 0);
            }
        }
        #[cfg(target_os = "macos")]
        {
            for path in [
                "/System/Library/Fonts/PingFang.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/System/Library/Fonts/AppleSDGothicNeo.ttc",
                "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
                "/System/Library/Fonts/Apple Symbols.ttf",
            ] {
                push_path(std::path::PathBuf::from(path), 0);
            }
        }
        #[cfg(not(any(windows, target_os = "android", target_os = "macos")))]
        {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            let mut bin_fallbacks: Vec<(FontData, u32)> = Vec::new();
            for family in [
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "Source Han Sans SC",
                "Source Han Sans CN",
                "WenQuanYi Micro Hei",
                "WenQuanYi Zen Hei",
                "AR PL UMing CN",
                "Noto Sans CJK TC",
                "Noto Sans TC",
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "Noto Sans CJK KR",
                "Noto Sans KR",
                "Noto Sans Arabic",
                "Noto Sans Devanagari",
                "Noto Sans Thai",
                "Noto Sans Hebrew",
                "Noto Sans Symbols 2",
                "Noto Sans Symbols",
                "DejaVu Sans",
            ] {
                if let Some(id) = db.query(&fontdb::Query {
                    families: &[fontdb::Family::Name(family)],
                    weight: fontdb::Weight::NORMAL,
                    style: fontdb::Style::Normal,
                    stretch: fontdb::Stretch::Normal,
                }) && let Some(face) = db.face(id)
                {
                    let idx = face.index;
                    match &face.source {
                        fontdb::Source::File(p) | fontdb::Source::SharedFile(p, _) => {
                            push_path(p.clone(), idx);
                        }
                        fontdb::Source::Binary(data) => {
                            bin_fallbacks.push((Arc::new(data.as_ref().as_ref().to_vec()), idx));
                        }
                    }
                }
            }
            for path in [
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
                "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            ] {
                push_path(std::path::PathBuf::from(path), 0);
            }
            drop(push_path);
            fallbacks.extend(bin_fallbacks);
        }

        Ok(Self {
            sans,
            sans_bold,
            sans_italic,
            mono,
            emoji,
            fallbacks,
        })
    }
}

struct CachedImage {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    pub size: (u32, u32),
}

struct AnimatedGif {
    frames: Vec<(Vec<u8>, f64)>,
    current: usize,
    next_at: f64,
    size: (u32, u32),
}

struct CachedMinimapImage {
    _texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    used: u64,
}

#[cfg(not(target_arch = "wasm32"))]
struct CachedYuvStream {
    y_tex: wgpu::Texture,
    u_tex: wgpu::Texture,
    v_tex: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    size: (u32, u32),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextPoint {
    pub key: String,
    pub byte: usize,
}

#[derive(Clone, Debug)]
pub struct Selection {
    pub anchor: TextPoint,
    pub focus: TextPoint,
}

const INLINE_EMOJI_PLACEHOLDER: &str = "\u{00A0}\u{00A0}\u{00A0}\u{00A0}\u{00A0}\u{00A0}";

struct CachedMarkdown {
    source_hash: u64,
    emoji_version: u64,
    source: String,
    inline_emojis: Vec<(std::ops::Range<usize>, String, String)>,
    doc: Document,
    preview: Preview,
}

pub struct Renderer {
    quad_pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    image_layout: wgpu::BindGroupLayout,
    #[cfg(not(target_arch = "wasm32"))]
    yuv_pipeline: wgpu::RenderPipeline,
    #[cfg(not(target_arch = "wasm32"))]
    yuv_layout: wgpu::BindGroupLayout,
    image_sampler: wgpu::Sampler,
    pub text: TextService,
    pub faces: Faces,
    pub ui_regular: FontChainHandle,
    pub ui_bold: FontChainHandle,
    pub mono: FontChainHandle,
    images: HashMap<String, CachedImage>,
    gifs: HashMap<String, AnimatedGif>,
    custom_emojis: HashMap<String, String>,
    custom_emojis_by_id: HashMap<String, String>,
    custom_emoji_version: u64,
    minimap: HashMap<String, CachedMinimapImage>,
    minimap_bytes: usize,
    minimap_clock: u64,
    #[cfg(not(target_arch = "wasm32"))]
    yuv_streams: HashMap<String, CachedYuvStream>,
    #[cfg(not(target_arch = "wasm32"))]
    h264_decoders: HashMap<String, openh264::decoder::Decoder>,
    icon_cache: HashMap<(Icon, u32, u32), wgpu::BindGroup>,
    markdown: HashMap<String, CachedMarkdown>,
    scenes: HashMap<String, (Scene, Rect)>,
    message_order: Vec<String>,
    pub selection: Option<Selection>,
    next_namespace: u32,
}

impl Renderer {
    pub fn new(ctx: &Ctx, fonts: FontPack) -> Result<Self, String> {
        let mut text = TextService::new();
        text.set_target(&ctx.device, ctx.surface_format);
        // Grayscale 2x2 quadrant coverage + sRGB-equivalent blending + pixel snapping (no subpixel RGB).
        text.set_quality(TextQuality {
            mode: AntialiasMode::Grayscale,
            dilate_px: 1.0,
            snap_baseline: true,
            snap_x: true,
            stem_darken: 0.0,
            sharpness: 1.0,
            gamma_mode: 3,
            kernel: 1,
        });

        let h_sans = text
            .map_font(fonts.sans, 0)
            .map_err(|e| format!("map sans font: {e:?}"))?;
        let h_bold = text
            .map_font(fonts.sans_bold, 0)
            .map_err(|e| format!("map bold font: {e:?}"))?;
        let h_italic = text
            .map_font(fonts.sans_italic, 0)
            .map_err(|e| format!("map italic font: {e:?}"))?;
        let h_mono = text
            .map_font(fonts.mono, 0)
            .map_err(|e| format!("map mono font: {e:?}"))?;
        let h_emoji = fonts
            .emoji
            .and_then(|data| text.map_font(data, 0).ok());
        let h_fallbacks: Vec<sanscale::FontHandle> = fonts
            .fallbacks
            .into_iter()
            .filter_map(|(data, idx)| text.map_font(data, idx).ok())
            .collect();

        let chain_with_fallbacks = |text: &mut TextService, mut list: Vec<sanscale::FontHandle>| {
            if let Some(em) = h_emoji {
                list.push(em);
            }
            list.extend_from_slice(&h_fallbacks);
            text.register_chain(&list).map_err(|e| format!("{e:?}"))
        };
        let ui_regular = chain_with_fallbacks(&mut text, vec![h_sans])?;
        let ui_bold = chain_with_fallbacks(&mut text, vec![h_bold, h_sans])?;
        let ui_italic = chain_with_fallbacks(&mut text, vec![h_italic, h_sans])?;
        let mono = chain_with_fallbacks(&mut text, vec![h_mono, h_sans])?;

        let faces = Faces {
            prose: [ui_regular, ui_bold, ui_italic, ui_bold],
            mono: [mono, mono, mono, mono],
        };

        let quad_shader = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("vibecord-quad-shader"),
                source: wgpu::ShaderSource::Wgsl(QUAD_SHADER.into()),
            });
        let quad_attrs = [
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 8,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 40,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32x4,
            },
        ];
        let quad_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vibecord-quad-pipeline"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &quad_shader,
                    entry_point: Some("vs"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<QuadVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &quad_attrs,
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &quad_shader,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: ctx.surface_format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });

        let image_layout =
            ctx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("vibecord-image-layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                });
        let image_pipe_layout =
            ctx.device
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("vibecord-image-pipe-layout"),
                    bind_group_layouts: &[Some(&image_layout)],
                    immediate_size: 0,
                });
        let image_shader = ctx
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("vibecord-image-shader"),
                source: wgpu::ShaderSource::Wgsl(IMAGE_SHADER.into()),
            });
        let image_attrs = [
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 8,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 16,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 24,
                shader_location: 3,
                format: wgpu::VertexFormat::Float32x2,
            },
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 4,
                format: wgpu::VertexFormat::Float32x4,
            },
        ];
        let image_pipeline = ctx
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("vibecord-image-pipeline"),
                layout: Some(&image_pipe_layout),
                vertex: wgpu::VertexState {
                    module: &image_shader,
                    entry_point: Some("vs"),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<ImageVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &image_attrs,
                    })],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &image_shader,
                    entry_point: Some("fs"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: ctx.surface_format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            });
        let image_sampler = ctx.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vibecord-image-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        #[cfg(not(target_arch = "wasm32"))]
        let (yuv_layout, yuv_pipeline) = {
            let yuv_layout =
                ctx.device
                    .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("vibecord-yuv-layout"),
                        entries: &[
                            wgpu::BindGroupLayoutEntry {
                                binding: 0,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 1,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 2,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 3,
                                visibility: wgpu::ShaderStages::FRAGMENT,
                                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                                count: None,
                            },
                        ],
                    });
            let yuv_pipe_layout =
                ctx.device
                    .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("vibecord-yuv-pipe-layout"),
                        bind_group_layouts: &[Some(&yuv_layout)],
                        immediate_size: 0,
                    });
            let yuv_shader = ctx
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("vibecord-yuv-shader"),
                    source: wgpu::ShaderSource::Wgsl(YUV_SHADER.into()),
                });
            let yuv_pipeline = ctx
                .device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("vibecord-yuv-pipeline"),
                    layout: Some(&yuv_pipe_layout),
                    vertex: wgpu::VertexState {
                        module: &yuv_shader,
                        entry_point: Some("vs"),
                        buffers: &[Some(wgpu::VertexBufferLayout {
                            array_stride: std::mem::size_of::<ImageVertex>() as u64,
                            step_mode: wgpu::VertexStepMode::Vertex,
                            attributes: &image_attrs[..2],
                        })],
                        compilation_options: Default::default(),
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &yuv_shader,
                        entry_point: Some("fs"),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: ctx.surface_format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        })],
                        compilation_options: Default::default(),
                    }),
                    primitive: wgpu::PrimitiveState::default(),
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    multiview_mask: None,
                    cache: None,
                });
            (yuv_layout, yuv_pipeline)
        };

        Ok(Self {
            quad_pipeline,
            image_pipeline,
            image_layout,
            #[cfg(not(target_arch = "wasm32"))]
            yuv_pipeline,
            #[cfg(not(target_arch = "wasm32"))]
            yuv_layout,
            image_sampler,
            text,
            faces,
            ui_regular,
            ui_bold,
            mono,
            images: HashMap::new(),
            gifs: HashMap::new(),
            custom_emojis: HashMap::new(),
            custom_emojis_by_id: HashMap::new(),
            custom_emoji_version: 0,
            minimap: HashMap::new(),
            minimap_bytes: 0,
            minimap_clock: 0,
            #[cfg(not(target_arch = "wasm32"))]
            yuv_streams: HashMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            h264_decoders: HashMap::new(),
            icon_cache: HashMap::new(),
            markdown: HashMap::new(),
            scenes: HashMap::new(),
            message_order: Vec::new(),
            selection: None,
            next_namespace: 1,
        })
    }

    pub fn upload_image(&mut self, ctx: &Ctx, id: String, encoded: &[u8]) -> bool {
        if self.images.contains_key(&id) {
            return true;
        }
        if encoded.len() >= 6 && (&encoded[..6] == b"GIF89a" || &encoded[..6] == b"GIF87a") {
            use image::AnimationDecoder;
            if let Ok(dec) = image::codecs::gif::GifDecoder::new(std::io::Cursor::new(encoded)) {
                let mut frames = Vec::new();
                let mut total_bytes = 0usize;
                let mut dims = (0u32, 0u32);
                for frame_res in dec.into_frames() {
                    let Ok(frame) = frame_res else { break };
                    let (num, den) = frame.delay().numer_denom_ms();
                    let delay_ms = if den == 0 { 100.0 } else { (num as f64 / den as f64).max(20.0) };
                    let buf = frame.into_buffer();
                    let (w, h) = buf.dimensions();
                    if w == 0 || h == 0 {
                        continue;
                    }
                    dims = (w, h);
                    let raw = buf.into_raw();
                    total_bytes += raw.len();
                    frames.push((raw, delay_ms / 1000.0));
                    if frames.len() >= 120 || total_bytes >= 24 * 1024 * 1024 {
                        break;
                    }
                }
                let max_dim = ctx.device.limits().max_texture_dimension_2d.max(1);
                if !frames.is_empty() && dims.0 > 0 && dims.1 > 0 && dims.0 <= max_dim && dims.1 <= max_dim {
                    self.upload_rgba(ctx, id.clone(), dims.0, dims.1, &frames[0].0);
                    if frames.len() > 1 {
                        let first_delay = frames[0].1;
                        self.gifs.insert(
                            id,
                            AnimatedGif {
                                frames,
                                current: 0,
                                next_at: first_delay,
                                size: dims,
                            },
                        );
                    }
                    return true;
                }
            }
        }
        let Ok(img) = image::load_from_memory(encoded) else {
            return false;
        };
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            return false;
        }
        self.upload_rgba(ctx, id, w, h, &rgba);
        true
    }

    pub fn upload_rgba(&mut self, ctx: &Ctx, id: String, w: u32, h: u32, rgba: &[u8]) {
        if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
            return;
        }
        let max_dim = ctx.device.limits().max_texture_dimension_2d.max(1);
        let resized_buf;
        let (w, h, pixels) = if w > max_dim || h > max_dim {
            let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
            let nw = ((w as f32 * scale).floor() as u32).clamp(1, max_dim);
            let nh = ((h as f32 * scale).floor() as u32).clamp(1, max_dim);
            let Some(src) = image::RgbaImage::from_raw(
                w,
                h,
                rgba[..(w as usize) * (h as usize) * 4].to_vec(),
            ) else {
                return;
            };
            resized_buf =
                image::imageops::resize(&src, nw, nh, image::imageops::FilterType::Triangle)
                    .into_raw();
            (nw, nh, resized_buf.as_slice())
        } else {
            (w, h, &rgba[..(w as usize) * (h as usize) * 4])
        };
        let mip_levels = (w.max(h).ilog2() + 1).max(1);
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibecord-inline-img"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        upload_rgba_mips(&ctx.queue, &texture, w, h, pixels, mip_levels);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecord-inline-img-bg"),
            layout: &self.image_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                },
            ],
        });
        self.images.insert(
            id,
            CachedImage {
                texture,
                bind_group,
                size: (w, h),
            },
        );
    }

    pub fn tick_animations(&mut self, ctx: &Ctx, dt: f32) -> bool {
        if self.gifs.is_empty() {
            return false;
        }
        let step = (dt as f64).clamp(0.0, 0.1);
        let mut updated = false;
        for (id, gif) in &mut self.gifs {
            gif.next_at -= step;
            if gif.next_at <= 0.0 {
                gif.current = (gif.current + 1) % gif.frames.len();
                let (ref pixels, delay) = gif.frames[gif.current];
                gif.next_at = delay;
                if let Some(cached) = self.images.get(id)
                    && cached.size == gif.size
                {
                    let (w, h) = gif.size;
                    let mip_levels = (w.max(h).ilog2() + 1).max(1);
                    upload_rgba_mips(&ctx.queue, &cached.texture, w, h, pixels, mip_levels);
                    updated = true;
                }
            }
        }
        updated
    }

    pub fn has_animations(&self) -> bool {
        !self.gifs.is_empty()
    }

    pub fn update_stream_frame(&mut self, ctx: &Ctx, device_id: &str, encoded: &[u8]) -> bool {
        let Ok(img) = image::load_from_memory(encoded) else {
            return false;
        };
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        if w == 0 || h == 0 {
            return false;
        }
        let key = format!("stream:{device_id}");
        if let Some(existing) = self.images.get(&key) {
            if existing.size == (w, h) {
                ctx.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &existing.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * w),
                        rows_per_image: Some(h),
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
                return true;
            }
        }
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibecord-stream-frame"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        ctx.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibecord-stream-bg"),
            layout: &self.image_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                },
            ],
        });
        self.images.insert(
            key,
            CachedImage {
                texture,
                bind_group,
                size: (w, h),
            },
        );
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn update_h264_frame(&mut self, ctx: &Ctx, device_id: &str, annex_b: &[u8]) -> bool {
        use openh264::formats::YUVSource;

        if !self.h264_decoders.contains_key(device_id) {
            let Ok(dec) = openh264::decoder::Decoder::new() else {
                return false;
            };
            self.h264_decoders.insert(device_id.to_owned(), dec);
        }
        let decoder = self.h264_decoders.get_mut(device_id).unwrap();
        let mut decoded_any = false;
        let mut last_dims = (0u32, 0u32);
        let mut last_strides = (0u32, 0u32, 0u32);
        let mut y_plane = Vec::new();
        let mut u_plane = Vec::new();
        let mut v_plane = Vec::new();

        for nal in openh264::nal_units(annex_b) {
            if let Ok(Some(yuv)) = decoder.decode(nal) {
                let (w, h) = yuv.dimensions();
                if w >= 2 && h >= 2 {
                    let (sy, su, sv) = yuv.strides();
                    last_dims = (w as u32, h as u32);
                    last_strides = (sy as u32, su as u32, sv as u32);
                    y_plane.clear();
                    y_plane.extend_from_slice(yuv.y());
                    u_plane.clear();
                    u_plane.extend_from_slice(yuv.u());
                    v_plane.clear();
                    v_plane.extend_from_slice(yuv.v());
                    decoded_any = true;
                }
            }
        }
        if !decoded_any {
            return false;
        }
        let (w, h) = last_dims;
        let (sy, su, sv) = last_strides;
        let cw = (w / 2).max(1);
        let ch = (h / 2).max(1);
        let key = format!("stream:{device_id}");
        let needs_alloc = self
            .yuv_streams
            .get(&key)
            .is_none_or(|s| s.size != (w, h));
        if needs_alloc {
            let mk_tex = |label, tw, th| {
                ctx.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: tw,
                        height: th,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let y_tex = mk_tex("vibecord-stream-y", w, h);
            let u_tex = mk_tex("vibecord-stream-u", cw, ch);
            let v_tex = mk_tex("vibecord-stream-v", cw, ch);
            let yv = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uv = u_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let vv = v_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vibecord-stream-yuv-bg"),
                layout: &self.yuv_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&yv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&uv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&vv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                    },
                ],
            });
            self.yuv_streams.insert(
                key.clone(),
                CachedYuvStream {
                    y_tex,
                    u_tex,
                    v_tex,
                    bind_group,
                    size: (w, h),
                },
            );
        }
        let stream = self.yuv_streams.get(&key).unwrap();
        let upload_plane = |tex: &wgpu::Texture, data: &[u8], stride: u32, pw: u32, ph: u32| {
            let need = (stride as usize) * (ph as usize);
            if data.len() < need {
                return;
            }
            ctx.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &data[..need],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(ph),
                },
                wgpu::Extent3d {
                    width: pw,
                    height: ph,
                    depth_or_array_layers: 1,
                },
            );
        };
        upload_plane(&stream.y_tex, &y_plane, sy, w, h);
        upload_plane(&stream.u_tex, &u_plane, su, cw, ch);
        upload_plane(&stream.v_tex, &v_plane, sv, cw, ch);
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn update_yuv420_frame(
        &mut self,
        ctx: &Ctx,
        key: &str,
        w: u32,
        h: u32,
        y_plane: &[u8],
        u_plane: &[u8],
        v_plane: &[u8],
    ) -> bool {
        let cw = (w / 2).max(1);
        let ch = (h / 2).max(1);
        let y_need = (w as usize) * (h as usize);
        let c_need = (cw as usize) * (ch as usize);
        if w < 2 || h < 2 || y_plane.len() < y_need || u_plane.len() < c_need || v_plane.len() < c_need {
            return false;
        }
        let needs_alloc = self.yuv_streams.get(key).is_none_or(|s| s.size != (w, h));
        if needs_alloc {
            let mk_tex = |label, tw, th| {
                ctx.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: tw,
                        height: th,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let y_tex = mk_tex("vibenet-vid-y", w, h);
            let u_tex = mk_tex("vibenet-vid-u", cw, ch);
            let v_tex = mk_tex("vibenet-vid-v", cw, ch);
            let yv = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let uv = u_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let vv = v_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("vibenet-vid-yuv-bg"),
                layout: &self.yuv_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&yv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&uv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&vv),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                    },
                ],
            });
            self.yuv_streams.insert(
                key.to_owned(),
                CachedYuvStream {
                    y_tex,
                    u_tex,
                    v_tex,
                    bind_group,
                    size: (w, h),
                },
            );
        }
        let stream = self.yuv_streams.get(key).unwrap();
        let upload_plane = |tex: &wgpu::Texture, data: &[u8], pw: u32, ph: u32| {
            ctx.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pw),
                    rows_per_image: Some(ph),
                },
                wgpu::Extent3d {
                    width: pw,
                    height: ph,
                    depth_or_array_layers: 1,
                },
            );
        };
        upload_plane(&stream.y_tex, &y_plane[..y_need], w, h);
        upload_plane(&stream.u_tex, &u_plane[..c_need], cw, ch);
        upload_plane(&stream.v_tex, &v_plane[..c_need], cw, ch);
        true
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn remove_yuv(&mut self, key: &str) {
        self.yuv_streams.remove(key);
    }

    pub fn remove_image(&mut self, id: &str) {
        self.images.remove(id);
        self.gifs.remove(id);
    }

    pub fn remove_stream(&mut self, device_id: &str) {
        let key = format!("stream:{device_id}");
        self.images.remove(&key);
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.yuv_streams.remove(&key);
            self.h264_decoders.remove(device_id);
        }
    }

    pub fn image_size(&self, id: &str) -> Option<(u32, u32)> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(s) = self.yuv_streams.get(id) {
            return Some(s.size);
        }
        self.images.get(id).map(|i| i.size)
    }

    pub fn label(
        &mut self,
        layer: &mut Layer,
        text: &str,
        at: Vec2,
        size: f32,
        color: Color,
        bold: bool,
        clip: Rect,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let style = Style {
            chain: if bold { self.ui_bold } else { self.ui_regular },
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.0,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return 0.0;
        };
        let w = self.text.measure(block).width_em() * size;
        layer.draws.push(Draw {
            block,
            at,
            size,
            color,
            clip: Some(clip),
            paint: None,
        });
        w
    }

    /// Optically centers single-line text vertically inside `rect` using its cap-height baseline
    /// (matching Tau's `rect.y + rect.height / 2 - (baseline - 0.36) * size`).
    pub fn centered_label(
        &mut self,
        layer: &mut Layer,
        text: &str,
        rect: Rect,
        size: f32,
        color: Color,
        bold: bool,
        center_x: bool,
        clip: Rect,
    ) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let style = Style {
            chain: if bold { self.ui_bold } else { self.ui_regular },
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.0,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return 0.0;
        };
        let m = self.text.measure(block);
        let w = m.width_em() * size;
        let baseline = m.line(0).map_or(m.height_em() * 0.78, |l| l.baseline_em);
        let x = if center_x {
            rect.x + (rect.width - w) * 0.5
        } else {
            rect.x
        };
        let y = rect.y + rect.height * 0.5 - (baseline - 0.36) * size;
        layer.draws.push(Draw {
            block,
            at: Vec2::new(x, y),
            size,
            color,
            clip: Some(clip),
            paint: None,
        });
        w
    }

    pub fn centered_label_fit(
        &mut self,
        layer: &mut Layer,
        text: &str,
        rect: Rect,
        size: f32,
        color: Color,
        bold: bool,
        center_x: bool,
        clip: Rect,
    ) -> f32 {
        let fit_clip = intersect(rect, clip);
        if text.is_empty() || rect.width <= 4.0 || fit_clip.width <= 0.0 || fit_clip.height <= 0.0 {
            return 0.0;
        }
        if self.measure_text(text, size, bold).x <= rect.width + 0.5 {
            return self.centered_label(layer, text, rect, size, color, bold, center_x, fit_clip);
        }
        let ell_w = self.measure_text("…", size, bold).x;
        if ell_w >= rect.width {
            return self.centered_label(layer, "…", rect, size, color, bold, center_x, fit_clip);
        }
        let char_ends: Vec<usize> = text
            .char_indices()
            .map(|(i, c)| i + c.len_utf8())
            .collect();
        let (mut lo, mut hi) = (0usize, char_ends.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            let candidate = format!("{}…", text[..char_ends[mid - 1]].trim_end());
            if self.measure_text(&candidate, size, bold).x <= rect.width {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let fitted = if lo == 0 {
            "…".to_owned()
        } else {
            format!("{}…", text[..char_ends[lo - 1]].trim_end())
        };
        self.centered_label(layer, &fitted, rect, size, color, bold, center_x, fit_clip)
    }

    pub fn wrapped_text_height(&mut self, text: &str, width: f32, size: f32) -> f32 {
        if text.is_empty() || width <= 4.0 {
            return size * 1.25;
        }
        let style = Style {
            chain: self.ui_regular,
            wrap_em: Some((width / size).max(1.0)),
            align: Align::Left,
            line_spacing: 1.25,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return size * 1.25;
        };
        self.text.measure(block).height_em() * size
    }

    pub fn wrapped_text(
        &mut self,
        layer: &mut Layer,
        text: &str,
        at: Vec2,
        width: f32,
        size: f32,
        color: Color,
        mono: bool,
        clip: Rect,
    ) -> f32 {
        if text.is_empty() || width <= 4.0 {
            return size * 1.25;
        }
        let style = Style {
            chain: if mono { self.mono } else { self.ui_regular },
            wrap_em: Some((width / size).max(1.0)),
            align: Align::Left,
            line_spacing: 1.25,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return size * 1.25;
        };
        let h = self.text.measure(block).height_em() * size;
        layer.draws.push(Draw {
            block,
            at,
            size,
            color,
            clip: Some(clip),
            paint: None,
        });
        h
    }

    pub fn mono_preview_height(&mut self, text: &str, size: f32) -> f32 {
        if text.is_empty() {
            return size * 1.25;
        }
        let style = Style {
            chain: self.mono,
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.25,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return size * 1.25;
        };
        (self.text.measure(block).height_em() * size).max(size * 1.25)
    }

    pub fn mono_preview(
        &mut self,
        layer: &mut Layer,
        text: &str,
        at: Vec2,
        size: f32,
        color: Color,
        clip: Rect,
    ) -> f32 {
        if text.is_empty() {
            return size * 1.25;
        }
        let style = Style {
            chain: self.mono,
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.25,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return size * 1.25;
        };
        let h = self.text.measure(block).height_em() * size;
        layer.draws.push(Draw {
            block,
            at,
            size,
            color,
            clip: Some(clip),
            paint: None,
        });
        h
    }

    pub fn measure_text(&mut self, text: &str, size: f32, bold: bool) -> Vec2 {
        if text.is_empty() {
            return Vec2::new(0.0, size * 1.15);
        }
        let style = Style {
            chain: if bold { self.ui_bold } else { self.ui_regular },
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.0,
        };
        let Some(block) = self.text.shape_transient(text, &style) else {
            return Vec2::new(0.0, size * 1.15);
        };
        let m = self.text.measure(block).size_em();
        Vec2::new(m.x * size, m.y * size)
    }

    pub fn baseline_y(&mut self, text: &str, rect: Rect, size: f32, bold: bool) -> f32 {
        let style = Style {
            chain: if bold { self.ui_bold } else { self.ui_regular },
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.0,
        };
        let baseline = self
            .text
            .shape_transient(if text.is_empty() { "Ag" } else { text }, &style)
            .map(|b| {
                let m = self.text.measure(b);
                m.line(0).map_or(m.height_em() * 0.78, |l| l.baseline_em)
            })
            .unwrap_or(0.8);
        rect.y + rect.height * 0.5 - (baseline - 0.36) * size
    }

    pub fn set_custom_emojis(
        &mut self,
        by_name: HashMap<String, String>,
        by_id: HashMap<String, String>,
    ) {
        if self.custom_emojis != by_name || self.custom_emojis_by_id != by_id {
            self.custom_emojis = by_name;
            self.custom_emojis_by_id = by_id;
            self.custom_emoji_version = self.custom_emoji_version.wrapping_add(1);
        }
    }

    pub fn markdown_height(
        &mut self,
        key: &str,
        body: &str,
        width: f32,
        size: f32,
        alternate_theme: bool,
    ) -> f32 {
        let width = width.max(32.0);
        let hash = fnv1a(body.as_bytes());
        let emoji_ver = self.custom_emoji_version;
        let theme = Theme {
            alternate: alternate_theme,
            italic: true,
        };
        let needs_rebuild = match self.markdown.get(key) {
            Some(entry) => entry.source_hash != hash || entry.emoji_version != emoji_ver,
            None => true,
        };
        if needs_rebuild {
            let mut display = String::with_capacity(body.len());
            let mut inline_emojis: Vec<(std::ops::Range<usize>, String, String)> = Vec::new();
            if self.custom_emojis.is_empty() || !body.contains(':') {
                display.push_str(body);
            } else {
                let bytes = body.as_bytes();
                let mut i = 0usize;
                let mut in_fence = false;
                let mut in_inline_code = false;
                while i < bytes.len() {
                    if !in_inline_code && bytes[i..].starts_with(b"```") {
                        in_fence = !in_fence;
                        display.push_str("```");
                        i += 3;
                        continue;
                    }
                    if !in_fence && bytes[i] == b'`' {
                        in_inline_code = !in_inline_code;
                        display.push('`');
                        i += 1;
                        continue;
                    }
                    if !in_fence
                        && !in_inline_code
                        && (bytes[i..].starts_with(b"https://") || bytes[i..].starts_with(b"http://"))
                    {
                        let start = i;
                        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        display.push_str(&body[start..i]);
                        continue;
                    }
                    if !in_fence && !in_inline_code && bytes[i] == b'<' {
                        if let Some(rel_end) = body[i..].find('>') {
                            let tok = &body[i..=i + rel_end];
                            if let Some((em_name, em_id)) =
                                vibecord_proto::parse_custom_emoji_token(tok)
                            {
                                let lower = em_name.to_ascii_lowercase();
                                if let Some(att_id) = self
                                    .custom_emojis_by_id
                                    .get(em_id)
                                    .or_else(|| self.custom_emojis.get(&lower))
                                {
                                    let d_start = display.len();
                                    display.push_str(INLINE_EMOJI_PLACEHOLDER);
                                    let d_end = display.len();
                                    inline_emojis.push((d_start..d_end, att_id.clone(), lower));
                                    i += rel_end + 1;
                                    continue;
                                }
                            }
                        }
                    }
                    if !in_fence && !in_inline_code && bytes[i] == b':' {
                        let start = i + 1;
                        let mut end = start;
                        while end < bytes.len()
                            && end - start < 32
                            && (bytes[end].is_ascii_alphanumeric()
                                || bytes[end] == b'_'
                                || bytes[end] == b'-')
                        {
                            end += 1;
                        }
                        if end - start >= 2 && end < bytes.len() && bytes[end] == b':' {
                            let lower = body[start..end].to_ascii_lowercase();
                            if let Some(att_id) = self.custom_emojis.get(&lower) {
                                let d_start = display.len();
                                display.push_str(INLINE_EMOJI_PLACEHOLDER);
                                let d_end = display.len();
                                inline_emojis.push((d_start..d_end, att_id.clone(), lower));
                                i = end + 1;
                                continue;
                            }
                        }
                    }
                    let ch = body[i..].chars().next().unwrap();
                    display.push(ch);
                    i += ch.len_utf8();
                }
            }
            if let Some(entry) = self.markdown.get_mut(key) {
                entry.preview.release(&mut self.text);
                entry.doc = Document::new(&display);
                entry.source = display;
                entry.inline_emojis = inline_emojis;
                entry.source_hash = hash;
                entry.emoji_version = emoji_ver;
            } else {
                let ns = self.next_namespace;
                self.next_namespace = self.next_namespace.wrapping_add(1).max(1);
                let doc = Document::new(&display);
                self.markdown.insert(
                    key.to_owned(),
                    CachedMarkdown {
                        source_hash: hash,
                        emoji_version: emoji_ver,
                        source: display,
                        inline_emojis,
                        doc,
                        preview: Preview::new(ns),
                    },
                );
            }
        }
        let entry = self.markdown.get_mut(key).unwrap();
        entry
            .preview
            .sync(&entry.doc, &mut self.text, self.faces, theme, width, size);
        entry.preview.height.max(size * 1.25)
    }

    pub fn clear_scenes(&mut self) {
        self.scenes.clear();
        self.message_order.clear();
    }

    pub fn order_messages(&mut self, keys: impl Iterator<Item = String>) {
        self.message_order = keys.collect();
        if self.selection.as_ref().is_some_and(|s| {
            !self.message_order.contains(&s.anchor.key)
                || !self.message_order.contains(&s.focus.key)
        }) {
            self.selection = None;
        }
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    pub fn has_non_empty_selection(&self) -> bool {
        self.selection
            .as_ref()
            .is_some_and(|s| s.anchor != s.focus)
    }

    pub fn begin_selection(&mut self, point: TextPoint) {
        self.selection = Some(Selection {
            anchor: point.clone(),
            focus: point,
        });
    }

    pub fn extend_selection(&mut self, point: TextPoint) -> bool {
        if let Some(selection) = &mut self.selection
            && selection.focus != point
        {
            selection.focus = point;
            return true;
        }
        false
    }

    pub fn select_word_at(&mut self, point: &TextPoint) {
        let Some(entry) = self.markdown.get(&point.key) else {
            return;
        };
        let range = sanscale::edit::select_word_range(&entry.source, point.byte);
        self.selection = Some(Selection {
            anchor: TextPoint {
                key: point.key.clone(),
                byte: range.start,
            },
            focus: TextPoint {
                key: point.key.clone(),
                byte: range.end,
            },
        });
    }

    pub fn select_message(&mut self, key: &str) {
        let Some(entry) = self.markdown.get(key) else {
            return;
        };
        self.selection = Some(Selection {
            anchor: TextPoint {
                key: key.to_owned(),
                byte: 0,
            },
            focus: TextPoint {
                key: key.to_owned(),
                byte: entry.source.len(),
            },
        });
    }

    pub fn nearest_text(&self, point: Vec2) -> Option<TextPoint> {
        let mut nearest: Option<(TextPoint, f32, f32)> = None;
        for key in &self.message_order {
            let Some((scene, _)) = self.scenes.get(key) else {
                continue;
            };
            let Some(m) = self.markdown.get(key) else {
                continue;
            };
            if let Some((byte, dy, dx)) = m.preview.nearest_source(scene, point, &self.text, &m.doc)
                && nearest
                    .as_ref()
                    .is_none_or(|(_, y, x)| dy < *y || (dy == *y && dx < *x))
            {
                nearest = Some((
                    TextPoint {
                        key: key.clone(),
                        byte,
                    },
                    dy,
                    dx,
                ));
            }
        }
        nearest.map(|(pt, _, _)| pt)
    }

    /// Strict hit-test: returns a text position only when `point` actually lands on (or within
    /// tight margin of) a visible markdown glyph box, never snapping from empty space.
    pub fn text_at(&self, point: Vec2, max_dy: f32, max_dx: f32) -> Option<TextPoint> {
        let mut best: Option<(TextPoint, f32, f32)> = None;
        for key in &self.message_order {
            let Some((scene, clip)) = self.scenes.get(key) else {
                continue;
            };
            if !contains(*clip, point) {
                continue;
            }
            let Some(m) = self.markdown.get(key) else {
                continue;
            };
            if let Some((byte, dy, dx)) = m.preview.nearest_source(scene, point, &self.text, &m.doc)
                && dy <= max_dy
                && dx <= max_dx
                && best
                    .as_ref()
                    .is_none_or(|(_, y, x)| dy < *y || (dy == *y && dx < *x))
            {
                best = Some((
                    TextPoint {
                        key: key.clone(),
                        byte,
                    },
                    dy,
                    dx,
                ));
            }
        }
        best.map(|(pt, _, _)| pt)
    }

    fn selection_range(&self, key: &str) -> Option<std::ops::Range<usize>> {
        let s = self.selection.as_ref()?;
        let a = self.message_order.iter().position(|k| k == &s.anchor.key)?;
        let b = self.message_order.iter().position(|k| k == &s.focus.key)?;
        let i = self.message_order.iter().position(|k| k == key)?;
        let (start, end) = if (a, s.anchor.byte) <= (b, s.focus.byte) {
            (&s.anchor, &s.focus)
        } else {
            (&s.focus, &s.anchor)
        };
        if i < a.min(b) || i > a.max(b) {
            return None;
        }
        let len = self.markdown.get(key)?.source.len();
        let lo = if start.key == key {
            start.byte.min(len)
        } else {
            0
        };
        let hi = if end.key == key {
            end.byte.min(len)
        } else {
            len
        };
        (lo < hi).then_some(lo..hi)
    }

    pub fn selected_text(&self) -> Option<String> {
        if !self.has_non_empty_selection() {
            return None;
        }
        let parts: Vec<String> = self
            .message_order
            .iter()
            .filter_map(|key| {
                let range = self.selection_range(key)?;
                let m = self.markdown.get(key)?;
                let mut text = m.preview.copy_selection(&m.doc, range.clone());
                if !m.inline_emojis.is_empty() {
                    let mut search_from = 0usize;
                    for (r, _, name) in &m.inline_emojis {
                        if r.start < range.end && r.end > range.start
                            && let Some(pos) = text[search_from..].find(INLINE_EMOJI_PLACEHOLDER)
                        {
                            let at = search_from + pos;
                            let rep = format!(":{name}:");
                            text.replace_range(at..at + INLINE_EMOJI_PLACEHOLDER.len(), &rep);
                            search_from = at + rep.len();
                        }
                    }
                }
                Some(text)
            })
            .collect();
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    pub fn selection_endpoints(&self) -> Option<(Rect, Rect)> {
        if !self.has_non_empty_selection() {
            return None;
        }
        let mut first: Option<Rect> = None;
        let mut last: Option<Rect> = None;
        for key in &self.message_order {
            let Some(range) = self.selection_range(key) else {
                continue;
            };
            let Some((scene, clip)) = self.scenes.get(key) else {
                continue;
            };
            let Some(m) = self.markdown.get(key) else {
                continue;
            };
            for d in m.preview.selection(scene, &self.text, &m.doc, range) {
                let r = intersect(d.rect, *clip);
                if r.width <= 0.0 || r.height <= 0.0 {
                    continue;
                }
                if first.is_none() {
                    first = Some(Rect::new(r.x, r.y, 1.5, r.height));
                }
                last = Some(Rect::new(r.x + r.width, r.y, 1.5, r.height));
            }
        }
        Some((first?, last?))
    }

    pub fn selection_bounds(&self) -> Option<Rect> {
        if !self.has_non_empty_selection() {
            return None;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for key in &self.message_order {
            let Some(range) = self.selection_range(key) else {
                continue;
            };
            let Some((scene, clip)) = self.scenes.get(key) else {
                continue;
            };
            let Some(m) = self.markdown.get(key) else {
                continue;
            };
            for d in m.preview.selection(scene, &self.text, &m.doc, range) {
                let r = intersect(d.rect, *clip);
                if r.width <= 0.0 || r.height <= 0.0 {
                    continue;
                }
                min_x = min_x.min(r.x);
                min_y = min_y.min(r.y);
                max_x = max_x.max(r.x + r.width);
                max_y = max_y.max(r.y + r.height);
            }
        }
        (min_x < max_x && min_y < max_y).then(|| Rect::new(min_x, min_y, max_x - min_x, max_y - min_y))
    }

    pub fn grab_selection_endpoint(&mut self, drag_start: bool) {
        let Some(s) = &self.selection else {
            return;
        };
        let Some(a) = self.message_order.iter().position(|k| k == &s.anchor.key) else {
            return;
        };
        let Some(b) = self.message_order.iter().position(|k| k == &s.focus.key) else {
            return;
        };
        let (start, end) = if (a, s.anchor.byte) <= (b, s.focus.byte) {
            (s.anchor.clone(), s.focus.clone())
        } else {
            (s.focus.clone(), s.anchor.clone())
        };
        self.selection = Some(if drag_start {
            Selection {
                anchor: end,
                focus: start,
            }
        } else {
            Selection {
                anchor: start,
                focus: end,
            }
        });
    }

    pub fn paint_markdown(
        &mut self,
        layer: &mut Layer,
        key: &str,
        body: &str,
        at: Vec2,
        width: f32,
        size: f32,
        alternate_theme: bool,
        clip: Rect,
        offscreen: bool,
    ) -> f32 {
        let height = self.markdown_height(key, body, width, size, alternate_theme);
        let sel_range = if offscreen {
            None
        } else {
            self.selection_range(key)
        };
        let entry = self.markdown.get_mut(key).unwrap();
        let viewport = Rect::new(at.x, at.y, width.max(32.0), height + 8.0);
        let scene = entry
            .preview
            .scene(&mut self.text, &entry.doc, viewport, Vec2::default());
        for d in &scene.under {
            layer.rect(d.rect, d.color, clip);
        }
        if let Some(range) = sel_range {
            for d in entry
                .preview
                .selection(&scene, &self.text, &entry.doc, range)
            {
                layer.rect(d.rect, d.color, clip);
            }
        }
        for draw in &scene.draws {
            let mut d = *draw;
            d.clip = Some(match d.clip {
                Some(c) => intersect(c, clip),
                None => clip,
            });
            layer.draws.push(d);
        }
        for d in &scene.over {
            layer.rect(d.rect, d.color, clip);
        }
        for (range, att_id, _) in &entry.inline_emojis {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for d in entry
                .preview
                .selection(&scene, &self.text, &entry.doc, range.clone())
            {
                if d.rect.width > 0.0 && d.rect.height > 0.0 {
                    min_x = min_x.min(d.rect.x);
                    min_y = min_y.min(d.rect.y);
                    max_x = max_x.max(d.rect.x + d.rect.width);
                    max_y = max_y.max(d.rect.y + d.rect.height);
                }
            }
            if max_x > min_x && max_y > min_y {
                let cx = (min_x + max_x) * 0.5;
                let cy = (min_y + max_y) * 0.5;
                let span_w = max_x - min_x;
                let pad_x = (span_w * 0.11).max(2.0);
                let side = (span_w - pad_x * 2.0)
                    .max(4.0)
                    .min((max_y - min_y) * 1.18);
                let box_rect = Rect::new(cx - side * 0.5, cy - side * 0.5, side, side);
                if let Some(img_size) = self.images.get(att_id).map(|i| i.size) {
                    layer.image_contain(att_id.clone(), box_rect, img_size, [2.0; 4], clip);
                } else {
                    layer.rounded(box_rect, [4.0; 4], color(0x253041), clip);
                }
            }
        }
        if !offscreen {
            self.scenes.insert(key.to_owned(), (scene, clip));
        }
        height
    }

    pub fn hit_markdown_link(&self, key: &str, point: Vec2) -> Option<String> {
        let entry = self.markdown.get(key)?;
        let (scene, clip) = self.scenes.get(key)?;
        if !contains(*clip, point) {
            return None;
        }
        entry.preview.hit_link(scene, point, &self.text)
    }

    pub fn hit_any_markdown_link(&self, point: Vec2) -> Option<String> {
        for (key, (scene, clip)) in &self.scenes {
            if contains(*clip, point)
                && let Some(entry) = self.markdown.get(key)
                && let Some(url) = entry.preview.hit_link(scene, point, &self.text)
            {
                return Some(url);
            }
        }
        None
    }

    pub fn touch_minimap(&mut self, key: &str) -> bool {
        let Some(img) = self.minimap.get_mut(key) else {
            return false;
        };
        self.minimap_clock += 1;
        img.used = self.minimap_clock;
        true
    }

    pub fn render_to_minimap(
        &mut self,
        ctx: &Ctx,
        key: String,
        logical_w: f32,
        logical_h: f32,
        tex_w: u32,
        tex_h: u32,
        layer: &Layer,
    ) {
        let (tex_w, tex_h) = (tex_w.max(1), tex_h.max(1));
        let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vibenet-minimap"),
            size: wgpu::Extent3d {
                width: tex_w,
                height: tex_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: ctx.surface_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let lw = logical_w.max(1.0);
        let lh = logical_h.max(1.0);
        let sx = tex_w as f32 / lw;
        let sy = tex_h as f32 / lh;
        self.encode_layer(
            ctx,
            &view,
            (tex_w, tex_h),
            (lw, lh),
            sx.min(sy).clamp(0.08, 2.0),
            Color([0.0, 0.0, 0.0, 0.0]),
            layer,
        );
        let bind_group = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vibenet-minimap-bg"),
            layout: &self.image_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                },
            ],
        });
        self.minimap_clock += 1;
        let bytes = (tex_w as usize) * (tex_h as usize) * 4;
        if let Some(old) = self.minimap.remove(&key) {
            self.minimap_bytes = self
                .minimap_bytes
                .saturating_sub((old.width as usize) * (old.height as usize) * 4);
        }
        const MINIMAP_VRAM_LIMIT: usize = 24 * 1024 * 1024;
        while self.minimap_bytes + bytes > MINIMAP_VRAM_LIMIT && !self.minimap.is_empty() {
            let Some(oldest) = self
                .minimap
                .iter()
                .min_by_key(|(_, img)| img.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.minimap.remove(&oldest) {
                self.minimap_bytes = self
                    .minimap_bytes
                    .saturating_sub((old.width as usize) * (old.height as usize) * 4);
            }
        }
        self.minimap_bytes += bytes;
        self.minimap.insert(
            key,
            CachedMinimapImage {
                _texture: texture,
                bind_group,
                width: tex_w,
                height: tex_h,
                used: self.minimap_clock,
            },
        );
    }

    pub fn submit(&mut self, ctx: &Ctx, view: &wgpu::TextureView, clear: Color, layer: &Layer) {
        let (sw, sh) = ctx.size();
        let sw_f = sw.max(1) as f32;
        let sh_f = sh.max(1) as f32;
        self.encode_layer(
            ctx,
            view,
            (sw, sh),
            (sw_f, sh_f),
            ctx.scale_factor() as f32,
            clear,
            layer,
        );
    }

    fn encode_layer(
        &mut self,
        ctx: &Ctx,
        view: &wgpu::TextureView,
        (sw, sh): (u32, u32),
        (lw, lh): (f32, f32),
        pixel_scale: f32,
        clear: Color,
        layer: &Layer,
    ) {
        let sw_f = lw.max(1.0);
        let sh_f = lh.max(1.0);
        let sx = sw.max(1) as f32 / sw_f;
        let sy = sh.max(1) as f32 / sh_f;
        let scale_clip = |r: Rect| Rect::new(r.x * sx, r.y * sy, r.width * sx, r.height * sy);

        self.text.set_target(&ctx.device, ctx.surface_format);
        self.text.set_transform([
            2.0 / sw_f, 0.0, 0.0, 0.0,
            0.0, -2.0 / sh_f, 0.0, 0.0,
            0.0, 0.0, -1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
        ]);
        self.text.set_pixel_scale(pixel_scale);

        let mut boundaries = layer.boundaries.clone();
        let end = (
            layer.rects.len(),
            layer.draws.len(),
            layer.images.len(),
            layer.icons.len(),
        );
        if boundaries.last() != Some(&end) {
            boundaries.push(end);
        }

        // Rasterize and cache any newly requested icons before encoding the render pass.
        for &(icon, hex_color, rect, _) in &layer.icons {
            let px = (rect.width.max(rect.height).round() as u32).clamp(8, 128);
            let key = (icon, px, hex_color);
            if !self.icon_cache.contains_key(&key) {
                let rgba = icon.rasterize(px, hex_color);
                let texture = ctx.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("vibenet-icon"),
                    size: wgpu::Extent3d {
                        width: px,
                        height: px,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                ctx.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &rgba,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * px),
                        rows_per_image: Some(px),
                    },
                    wgpu::Extent3d {
                        width: px,
                        height: px,
                        depth_or_array_layers: 1,
                    },
                );
                let tex_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("vibenet-icon-bg"),
                    layout: &self.image_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&tex_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.image_sampler),
                        },
                    ],
                });
                self.icon_cache.insert(key, bg);
            }
        }

        let mut quad_slices = Vec::with_capacity(boundaries.len());
        let mut text_batches = Vec::with_capacity(boundaries.len());
        let mut image_slices = Vec::with_capacity(boundaries.len());
        let mut icon_slices = Vec::with_capacity(boundaries.len());

        let mut prev = (0usize, 0usize, 0usize, 0usize);
        for next in boundaries {
            let mut verts_by_clip: Vec<(Rect, Vec<QuadVertex>)> = Vec::new();
            for shape in &layer.rects[prev.0..next.0] {
                let clip = intersect(shape.clip, Rect::new(0.0, 0.0, sw_f, sh_f));
                if clip.width <= 0.0 || clip.height <= 0.0 {
                    continue;
                }
                let q = quad_vertices(shape.rect, shape.corners, shape.color, sw_f, sh_f);
                if let Some((last_clip, buf)) = verts_by_clip.last_mut() {
                    if *last_clip == clip {
                        buf.extend_from_slice(&q);
                        continue;
                    }
                }
                verts_by_clip.push((clip, q.to_vec()));
            }
            let buffers: Vec<(Rect, wgpu::Buffer, u32)> = verts_by_clip
                .into_iter()
                .map(|(clip, verts)| {
                    let count = verts.len() as u32;
                    let buf = ctx.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("vibenet-quads"),
                        contents: bytemuck::cast_slice(&verts),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                    (clip, buf, count)
                })
                .collect();
            quad_slices.push(buffers);

            let draws = &layer.draws[prev.1..next.1];
            let batch = if draws.is_empty() {
                None
            } else {
                Some(self.text.prepare(&ctx.device, &ctx.queue, draws))
            };
            text_batches.push(batch);

            let mut img_draws = Vec::new();
            for img_draw in &layer.images[prev.2..next.2] {
                let id = &img_draw.id;
                #[cfg(not(target_arch = "wasm32"))]
                let has_stream = self.yuv_streams.contains_key(id);
                #[cfg(target_arch = "wasm32")]
                let has_stream = false;
                if self.images.contains_key(id) || self.minimap.contains_key(id) || has_stream {
                    let clip = intersect(img_draw.clip, Rect::new(0.0, 0.0, sw_f, sh_f));
                    if clip.width > 0.0 && clip.height > 0.0 {
                        let iv = image_vertices(
                            img_draw.rect,
                            img_draw.uv,
                            img_draw.corners,
                            img_draw.rot_turns,
                            sw_f,
                            sh_f,
                        );
                        let buf = ctx.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("vibenet-img-quad"),
                            contents: bytemuck::cast_slice(&iv),
                            usage: wgpu::BufferUsages::VERTEX,
                        });
                        img_draws.push((id.clone(), clip, buf));
                    }
                }
            }
            image_slices.push(img_draws);

            let mut ic_draws = Vec::new();
            for &(icon, hex_color, rect, clip) in &layer.icons[prev.3..next.3] {
                let clip = intersect(clip, Rect::new(0.0, 0.0, sw_f, sh_f));
                if clip.width > 0.0 && clip.height > 0.0 {
                    let px = (rect.width.max(rect.height).round() as u32).clamp(8, 128);
                    let iv = image_vertices(rect, [0.0, 0.0, 1.0, 1.0], [0.0; 4], 0, sw_f, sh_f);
                    let buf = ctx.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("vibenet-icon-quad"),
                        contents: bytemuck::cast_slice(&iv),
                        usage: wgpu::BufferUsages::VERTEX,
                    });
                    ic_draws.push(((icon, px, hex_color), clip, buf));
                }
            }
            icon_slices.push(ic_draws);
            prev = next;
        }

        let mut encoder = ctx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("vibenet-frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vibenet-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: clear.0[0] as f64,
                            g: clear.0[1] as f64,
                            b: clear.0[2] as f64,
                            a: clear.0[3] as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });

            for idx in 0..quad_slices.len() {
                if !quad_slices[idx].is_empty() {
                    pass.set_pipeline(&self.quad_pipeline);
                    for (clip, buf, count) in &quad_slices[idx] {
                        if set_scissor(&mut pass, scale_clip(*clip), sw, sh) {
                            pass.set_vertex_buffer(0, buf.slice(..));
                            pass.draw(0..*count, 0..1);
                        }
                    }
                }
                if !image_slices[idx].is_empty() {
                    for (id, clip, buf) in &image_slices[idx] {
                        #[cfg(not(target_arch = "wasm32"))]
                        if let Some(yuv) = self.yuv_streams.get(id) {
                            if set_scissor(&mut pass, scale_clip(*clip), sw, sh) {
                                pass.set_pipeline(&self.yuv_pipeline);
                                pass.set_bind_group(0, &yuv.bind_group, &[]);
                                pass.set_vertex_buffer(0, buf.slice(..));
                                pass.draw(0..6, 0..1);
                            }
                            continue;
                        }
                        if let Some(bg) = self
                            .images
                            .get(id)
                            .map(|img| &img.bind_group)
                            .or_else(|| self.minimap.get(id).map(|m| &m.bind_group))
                            && set_scissor(&mut pass, scale_clip(*clip), sw, sh)
                        {
                            pass.set_pipeline(&self.image_pipeline);
                            pass.set_bind_group(0, bg, &[]);
                            pass.set_vertex_buffer(0, buf.slice(..));
                            pass.draw(0..6, 0..1);
                        }
                    }
                }
                if !icon_slices[idx].is_empty() {
                    pass.set_pipeline(&self.image_pipeline);
                    for (key, clip, buf) in &icon_slices[idx] {
                        if let Some(bg) = self.icon_cache.get(key)
                            && set_scissor(&mut pass, scale_clip(*clip), sw, sh)
                        {
                            pass.set_bind_group(0, bg, &[]);
                            pass.set_vertex_buffer(0, buf.slice(..));
                            pass.draw(0..6, 0..1);
                        }
                    }
                }
                if let Some(batch) = &text_batches[idx] {
                    for (seg_idx, seg) in batch.segments().iter().enumerate() {
                        let c = seg.clip.unwrap_or(Rect::new(0.0, 0.0, sw_f, sh_f));
                        if set_scissor(&mut pass, scale_clip(c), sw, sh) {
                            self.text.draw_segment(&mut pass, batch, seg_idx);
                        }
                    }
                }
            }
        }
        ctx.queue.submit(Some(encoder.finish()));
    }
}

fn set_scissor(pass: &mut wgpu::RenderPass<'_>, clip: Rect, sw: u32, sh: u32) -> bool {
    let x0 = (clip.x.floor().max(0.0) as u32).min(sw);
    let y0 = (clip.y.floor().max(0.0) as u32).min(sh);
    let x1 = ((clip.x + clip.width).ceil().max(0.0) as u32).min(sw);
    let y1 = ((clip.y + clip.height).ceil().max(0.0) as u32).min(sh);
    if x1 > x0 && y1 > y0 {
        pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
        true
    } else {
        false
    }
}

fn quad_vertices(
    r: Rect,
    corners: [f32; 4],
    color: Color,
    sw: f32,
    sh: f32,
) -> [QuadVertex; 6] {
    let x0 = r.x / sw * 2.0 - 1.0;
    let x1 = (r.x + r.width) / sw * 2.0 - 1.0;
    let y0 = 1.0 - r.y / sh * 2.0;
    let y1 = 1.0 - (r.y + r.height) / sh * 2.0;
    let hw = r.width * 0.5;
    let hh = r.height * 0.5;
    let hs = [hw, hh];
    let v = |pos, local| QuadVertex {
        position: pos,
        color: color.0,
        local,
        half_size: hs,
        corners,
    };
    let tl = v([x0, y0], [-hw, -hh]);
    let tr = v([x1, y0], [hw, -hh]);
    let br = v([x1, y1], [hw, hh]);
    let bl = v([x0, y1], [-hw, hh]);
    [tl, tr, br, tl, br, bl]
}

fn image_vertices(
    r: Rect,
    uv: [f32; 4],
    corners: [f32; 4],
    rot_turns: u8,
    sw: f32,
    sh: f32,
) -> [ImageVertex; 6] {
    let x0 = r.x / sw * 2.0 - 1.0;
    let x1 = (r.x + r.width) / sw * 2.0 - 1.0;
    let y0 = 1.0 - r.y / sh * 2.0;
    let y1 = 1.0 - (r.y + r.height) / sh * 2.0;
    let hw = r.width * 0.5;
    let hh = r.height * 0.5;
    let hs = [hw, hh];
    let [u0, v0, u1, v1] = uv;
    let uvs = match rot_turns & 3 {
        0 => [[u0, v0], [u1, v0], [u1, v1], [u0, v1]],
        1 => [[u0, v1], [u0, v0], [u1, v0], [u1, v1]],
        2 => [[u1, v1], [u0, v1], [u0, v0], [u1, v0]],
        _ => [[u1, v0], [u1, v1], [u0, v1], [u0, v0]],
    };
    let v = |position, uv, local| ImageVertex {
        position,
        uv,
        local,
        half_size: hs,
        corners,
    };
    let tl = v([x0, y0], uvs[0], [-hw, -hh]);
    let tr = v([x1, y0], uvs[1], [hw, -hh]);
    let br = v([x1, y1], uvs[2], [hw, hh]);
    let bl = v([x0, y1], uvs[3], [-hw, hh]);
    [tl, tr, br, tl, br, bl]
}

pub fn avatar_color(seed: &str) -> u32 {
    const PALETTE: [u32; 8] = [
        0x2e7db5, 0x6b5ce7, 0x2e9a74, 0xc26e35, 0xb54b72, 0x3f8f9e, 0x7b64b8, 0x4c8a47,
    ];
    PALETTE[(fnv1a(seed.as_bytes()) as usize) % PALETTE.len()]
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

const QUAD_SHADER: &str = r#"
struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) local: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) corners: vec4<f32>,
}
@vertex fn vs(
    @location(0) pos: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) local: vec2<f32>,
    @location(3) half_size: vec2<f32>,
    @location(4) corners: vec4<f32>,
) -> Out {
    return Out(vec4<f32>(pos, 0.0, 1.0), color, local, half_size, corners);
}
@fragment fn fs(in: Out) -> @location(0) vec4<f32> {
    let top = select(in.corners.x, in.corners.y, in.local.x > 0.0);
    let bottom = select(in.corners.w, in.corners.z, in.local.x > 0.0);
    let radius = select(top, bottom, in.local.y > 0.0);
    let q = abs(in.local) - in.half_size + vec2<f32>(radius);
    let dist = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let cov = clamp(0.5 - dist / max(fwidth(dist), 1.0), 0.0, 1.0);
    return vec4<f32>(in.color.rgb, in.color.a * select(1.0, cov, radius > 0.0));
}
"#;

const IMAGE_SHADER: &str = r#"
struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) local: vec2<f32>,
    @location(2) half_size: vec2<f32>,
    @location(3) corners: vec4<f32>,
}
@group(0) @binding(0) var image_tex: texture_2d<f32>;
@group(0) @binding(1) var image_sampler: sampler;
@vertex fn vs(
    @location(0) pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) local: vec2<f32>,
    @location(3) half_size: vec2<f32>,
    @location(4) corners: vec4<f32>,
) -> Out {
    return Out(vec4<f32>(pos, 0.0, 1.0), uv, local, half_size, corners);
}
@fragment fn fs(in: Out) -> @location(0) vec4<f32> {
    let col = textureSample(image_tex, image_sampler, in.uv);
    let top = select(in.corners.x, in.corners.y, in.local.x > 0.0);
    let bottom = select(in.corners.w, in.corners.z, in.local.x > 0.0);
    let radius = select(top, bottom, in.local.y > 0.0);
    let q = abs(in.local) - in.half_size + vec2<f32>(radius);
    let dist = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let cov = clamp(0.5 - dist / max(fwidth(dist), 1.0), 0.0, 1.0);
    return vec4<f32>(col.rgb, col.a * select(1.0, cov, radius > 0.0));
}
"#;

#[cfg(not(target_arch = "wasm32"))]
const YUV_SHADER: &str = r#"
struct Out {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}
@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var u_tex: texture_2d<f32>;
@group(0) @binding(2) var v_tex: texture_2d<f32>;
@group(0) @binding(3) var yuv_sampler: sampler;

@vertex fn vs(@location(0) pos: vec2<f32>, @location(1) uv: vec2<f32>) -> Out {
    return Out(vec4<f32>(pos, 0.0, 1.0), uv);
}

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(high, low, c <= vec3<f32>(0.04045));
}

@fragment fn fs(in: Out) -> @location(0) vec4<f32> {
    let y = (textureSample(y_tex, yuv_sampler, in.uv).r - (16.0 / 255.0)) * (255.0 / 219.0);
    let u = textureSample(u_tex, yuv_sampler, in.uv).r - 0.5;
    let v = textureSample(v_tex, yuv_sampler, in.uv).r - 0.5;
    let r = y + 1.5748 * v;
    let g = y - 0.1873 * u - 0.4681 * v;
    let b = y + 1.8556 * u;
    let srgb = clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(srgb_to_linear(srgb), 1.0);
}
"#;

fn upload_rgba_mips(
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    w: u32,
    h: u32,
    pixels: &[u8],
    mip_levels: u32,
) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * w),
            rows_per_image: Some(h),
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    if mip_levels <= 1 {
        return;
    }
    let mut srgb_to_lin = [0.0f32; 256];
    for (i, slot) in srgb_to_lin.iter_mut().enumerate() {
        let c = i as f32 / 255.0;
        *slot = if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        };
    }
    let lin_to_srgb = |l: f32| -> u8 {
        let c = l.clamp(0.0, 1.0);
        let s = if c <= 0.0031308 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        };
        (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
    };
    let mut cur_w = w;
    let mut cur_h = h;
    let mut cur = pixels.to_vec();
    for level in 1..mip_levels {
        let nw = (cur_w / 2).max(1);
        let nh = (cur_h / 2).max(1);
        let mut next = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh {
            let sy0 = (y * 2).min(cur_h - 1);
            let sy1 = (sy0 + 1).min(cur_h - 1);
            for x in 0..nw {
                let sx0 = (x * 2).min(cur_w - 1);
                let sx1 = (sx0 + 1).min(cur_w - 1);
                let mut r = 0.0f32;
                let mut g = 0.0f32;
                let mut b = 0.0f32;
                let mut a = 0.0f32;
                for &(sx, sy) in &[(sx0, sy0), (sx1, sy0), (sx0, sy1), (sx1, sy1)] {
                    let off = ((sy as usize) * (cur_w as usize) + (sx as usize)) * 4;
                    let alpha = cur[off + 3] as f32 / 255.0;
                    r += srgb_to_lin[cur[off] as usize] * alpha;
                    g += srgb_to_lin[cur[off + 1] as usize] * alpha;
                    b += srgb_to_lin[cur[off + 2] as usize] * alpha;
                    a += alpha;
                }
                let out = ((y as usize) * (nw as usize) + (x as usize)) * 4;
                let avg_a = a * 0.25;
                next[out + 3] = (avg_a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                if a > 1e-5 {
                    let inv = 1.0 / a;
                    next[out] = lin_to_srgb(r * inv);
                    next[out + 1] = lin_to_srgb(g * inv);
                    next[out + 2] = lin_to_srgb(b * inv);
                }
            }
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: level,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &next,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * nw),
                rows_per_image: Some(nh),
            },
            wgpu::Extent3d {
                width: nw,
                height: nh,
                depth_or_array_layers: 1,
            },
        );
        cur_w = nw;
        cur_h = nh;
        cur = next;
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn twemoji_colr_maps_and_shapes_in_sanscale() {
        let fonts = FontPack::load_native().expect("load native fonts");
        let emoji_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts/emoji.ttf");
        let emoji = sanscale::read_font_file(&emoji_path).expect("read Twemoji COLR");
        let mut text = TextService::new();
        let h_sans = text.map_font(fonts.sans, 0).unwrap();
        let h_emoji = text.map_font(emoji, 0).expect("map Twemoji COLR in sanscale");
        let chain = text.register_chain(&[h_sans, h_emoji]).unwrap();
        let style = Style {
            chain,
            wrap_em: None,
            align: Align::Left,
            line_spacing: 1.0,
        };
        let block = text.shape_transient("hi 😀🔥👍🚨🌀", &style).unwrap();
        assert!(text.measure(block).width_em() > 5.0);
    }
}
