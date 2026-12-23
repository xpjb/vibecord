//! Crisp 24x24 vector UI icons rasterized at exact physical pixel size via tiny-skia.
use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Icon {
    Hash,
    Forum,
    Speaker,
    Mic,
    MicOff,
    Headphones,
    HeadphonesOff,
    Monitor,
    PhoneOff,
    Gear,
    Download,
    Mail,
    Plus,
    Attach,
    Send,
    Reply,
    Smile,
    Copy,
    Edit,
    Trash,
    Back,
    Menu,
    Expand,
    Close,
    Autoscroll,
    FileText,
    Pin,
    Search,
    Play,
    ZoomIn,
    ZoomOut,
    RotateCw,
    ChevronLeft,
    ChevronRight,
    Image,
    ExternalLink,
}

impl Icon {
    pub fn rasterize(self, size: u32, hex_color: u32) -> Vec<u8> {
        let size = size.clamp(8, 128);
        let mut pixmap = Pixmap::new(size, size).expect("icon pixmap");
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            ((hex_color >> 16) & 255) as u8,
            ((hex_color >> 8) & 255) as u8,
            (hex_color & 255) as u8,
            255,
        );
        paint.anti_alias = true;
        let transform = Transform::from_scale(size as f32 / 24.0, size as f32 / 24.0);
        let stroke = Stroke {
            width: 2.0,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };
        let thin_stroke = Stroke {
            width: 1.85,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        };

        let mut p = PathBuilder::new();
        match self {
            Self::Hash => {
                p.move_to(9.5, 4.0);
                p.line_to(7.5, 20.0);
                p.move_to(16.5, 4.0);
                p.line_to(14.5, 20.0);
                p.move_to(4.5, 9.0);
                p.line_to(20.0, 9.0);
                p.move_to(4.0, 15.0);
                p.line_to(19.5, 15.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Forum => {
                // Two overlapping chat bubbles (Discord forum icon)
                p.move_to(4.0, 5.0);
                p.line_to(14.5, 5.0);
                p.quad_to(16.0, 5.0, 16.0, 6.5);
                p.line_to(16.0, 12.5);
                p.quad_to(16.0, 14.0, 14.5, 14.0);
                p.line_to(8.0, 14.0);
                p.line_to(4.5, 16.8);
                p.line_to(4.5, 14.0);
                p.line_to(4.0, 14.0);
                p.quad_to(2.5, 14.0, 2.5, 12.5);
                p.line_to(2.5, 6.5);
                p.quad_to(2.5, 5.0, 4.0, 5.0);
                p.close();
                p.move_to(18.0, 9.5);
                p.line_to(19.8, 9.5);
                p.quad_to(21.2, 9.5, 21.2, 11.0);
                p.line_to(21.2, 16.5);
                p.quad_to(21.2, 18.0, 19.8, 18.0);
                p.line_to(19.2, 18.0);
                p.line_to(19.2, 20.5);
                p.line_to(16.0, 18.0);
                p.line_to(10.5, 18.0);
                p.quad_to(9.5, 18.0, 9.5, 17.0);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Speaker => {
                p.move_to(3.5, 9.5);
                p.line_to(7.5, 9.5);
                p.line_to(12.5, 5.2);
                p.line_to(12.5, 18.8);
                p.line_to(7.5, 14.5);
                p.line_to(3.5, 14.5);
                p.close();
                if let Some(path) = p.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
                let mut w = PathBuilder::new();
                w.move_to(16.0, 8.8);
                w.quad_to(18.4, 12.0, 16.0, 15.2);
                w.move_to(18.8, 6.2);
                w.quad_to(22.2, 12.0, 18.8, 17.8);
                stroke_into(&mut pixmap, w, &paint, &thin_stroke, transform);
            }
            Self::Mic | Self::MicOff => {
                p.move_to(9.0, 6.0);
                p.quad_to(9.0, 3.0, 12.0, 3.0);
                p.quad_to(15.0, 3.0, 15.0, 6.0);
                p.line_to(15.0, 11.5);
                p.quad_to(15.0, 14.5, 12.0, 14.5);
                p.quad_to(9.0, 14.5, 9.0, 11.5);
                p.close();
                p.move_to(6.0, 11.5);
                p.cubic_to(6.0, 15.5, 8.7, 18.0, 12.0, 18.0);
                p.cubic_to(15.3, 18.0, 18.0, 15.5, 18.0, 11.5);
                p.move_to(12.0, 18.0);
                p.line_to(12.0, 21.0);
                p.move_to(8.8, 21.0);
                p.line_to(15.2, 21.0);
                if matches!(self, Self::MicOff) {
                    p.move_to(4.0, 4.0);
                    p.line_to(20.0, 20.0);
                }
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Headphones | Self::HeadphonesOff => {
                p.move_to(4.5, 14.0);
                p.line_to(4.5, 12.0);
                p.cubic_to(4.5, 7.2, 7.8, 4.0, 12.0, 4.0);
                p.cubic_to(16.2, 4.0, 19.5, 7.2, 19.5, 12.0);
                p.line_to(19.5, 14.0);
                p.move_to(4.5, 13.5);
                p.line_to(7.5, 13.5);
                p.line_to(7.5, 19.0);
                p.line_to(5.5, 19.0);
                p.quad_to(4.5, 19.0, 4.5, 17.8);
                p.close();
                p.move_to(19.5, 13.5);
                p.line_to(16.5, 13.5);
                p.line_to(16.5, 19.0);
                p.line_to(18.5, 19.0);
                p.quad_to(19.5, 19.0, 19.5, 17.8);
                p.close();
                if matches!(self, Self::HeadphonesOff) {
                    p.move_to(4.0, 4.0);
                    p.line_to(20.0, 20.0);
                }
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Monitor => {
                p.move_to(3.5, 5.0);
                p.line_to(20.5, 5.0);
                p.line_to(20.5, 16.0);
                p.line_to(3.5, 16.0);
                p.close();
                p.move_to(9.0, 19.5);
                p.line_to(15.0, 19.5);
                p.move_to(12.0, 16.0);
                p.line_to(12.0, 19.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::PhoneOff => {
                p.move_to(4.0, 15.0);
                p.cubic_to(7.5, 10.5, 16.5, 10.5, 20.0, 15.0);
                p.move_to(4.0, 15.0);
                p.line_to(6.2, 17.2);
                p.move_to(20.0, 15.0);
                p.line_to(17.8, 17.2);
                p.move_to(5.0, 5.0);
                p.line_to(19.0, 19.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Gear => {
                p.push_circle(12.0, 12.0, 3.2);
                p.push_circle(12.0, 12.0, 7.2);
                for i in 0..8 {
                    let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                    let (s, c) = a.sin_cos();
                    p.move_to(12.0 + c * 7.2, 12.0 + s * 7.2);
                    p.line_to(12.0 + c * 10.0, 12.0 + s * 10.0);
                }
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Download => {
                p.move_to(12.0, 4.0);
                p.line_to(12.0, 15.0);
                p.move_to(7.5, 10.8);
                p.line_to(12.0, 15.3);
                p.line_to(16.5, 10.8);
                p.move_to(4.5, 17.0);
                p.line_to(4.5, 19.5);
                p.line_to(19.5, 19.5);
                p.line_to(19.5, 17.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Mail => {
                p.move_to(3.5, 6.0);
                p.line_to(20.5, 6.0);
                p.line_to(20.5, 18.0);
                p.line_to(3.5, 18.0);
                p.close();
                p.move_to(4.2, 6.8);
                p.line_to(12.0, 13.0);
                p.line_to(19.8, 6.8);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Plus => {
                p.move_to(12.0, 5.0);
                p.line_to(12.0, 19.0);
                p.move_to(5.0, 12.0);
                p.line_to(19.0, 12.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Attach => {
                p.push_circle(12.0, 12.0, 8.8);
                p.move_to(12.0, 8.0);
                p.line_to(12.0, 16.0);
                p.move_to(8.0, 12.0);
                p.line_to(16.0, 12.0);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Send => {
                p.move_to(3.5, 4.5);
                p.line_to(21.0, 12.0);
                p.line_to(3.5, 19.5);
                p.line_to(6.8, 12.0);
                p.close();
                if let Some(path) = p.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            Self::Reply => {
                p.move_to(9.5, 7.0);
                p.line_to(4.5, 11.5);
                p.line_to(9.5, 16.0);
                p.move_to(5.0, 11.5);
                p.line_to(14.5, 11.5);
                p.quad_to(19.5, 11.5, 19.5, 17.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Smile => {
                p.push_circle(12.0, 12.0, 8.5);
                p.move_to(8.5, 14.2);
                p.quad_to(12.0, 17.4, 15.5, 14.2);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
                let mut eyes = PathBuilder::new();
                eyes.push_circle(9.2, 9.8, 1.1);
                eyes.push_circle(14.8, 9.8, 1.1);
                if let Some(path) = eyes.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            Self::Copy => {
                p.move_to(9.0, 9.0);
                p.line_to(19.0, 9.0);
                p.line_to(19.0, 19.5);
                p.line_to(9.0, 19.5);
                p.close();
                p.move_to(15.0, 9.0);
                p.line_to(15.0, 5.0);
                p.line_to(5.0, 5.0);
                p.line_to(5.0, 15.5);
                p.line_to(9.0, 15.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Edit => {
                p.move_to(15.5, 4.5);
                p.line_to(19.5, 8.5);
                p.line_to(8.5, 19.5);
                p.line_to(4.5, 19.5);
                p.line_to(4.5, 15.5);
                p.close();
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Trash => {
                p.move_to(5.0, 7.0);
                p.line_to(19.0, 7.0);
                p.move_to(9.5, 7.0);
                p.line_to(9.5, 4.5);
                p.line_to(14.5, 4.5);
                p.line_to(14.5, 7.0);
                p.move_to(7.0, 7.0);
                p.line_to(8.0, 19.5);
                p.line_to(16.0, 19.5);
                p.line_to(17.0, 7.0);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Back => {
                p.move_to(15.0, 5.5);
                p.line_to(8.5, 12.0);
                p.line_to(15.0, 18.5);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Menu => {
                p.move_to(4.5, 7.0);
                p.line_to(19.5, 7.0);
                p.move_to(4.5, 12.0);
                p.line_to(19.5, 12.0);
                p.move_to(4.5, 17.0);
                p.line_to(19.5, 17.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Expand => {
                p.move_to(14.5, 4.5);
                p.line_to(19.5, 4.5);
                p.line_to(19.5, 9.5);
                p.move_to(19.5, 4.5);
                p.line_to(13.5, 10.5);
                p.move_to(9.5, 19.5);
                p.line_to(4.5, 19.5);
                p.line_to(4.5, 14.5);
                p.move_to(4.5, 19.5);
                p.line_to(10.5, 13.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Close => {
                p.move_to(6.0, 6.0);
                p.line_to(18.0, 18.0);
                p.move_to(18.0, 6.0);
                p.line_to(6.0, 18.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Autoscroll => {
                // Up chevron, center dot, down chevron (standard Windows/Tau autoscroll glyph)
                p.move_to(8.5, 7.5);
                p.line_to(12.0, 4.0);
                p.line_to(15.5, 7.5);
                p.move_to(8.5, 16.5);
                p.line_to(12.0, 20.0);
                p.line_to(15.5, 16.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
                let mut dot = PathBuilder::new();
                dot.push_circle(12.0, 12.0, 2.2);
                if let Some(path) = dot.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            Self::FileText => {
                p.move_to(6.5, 3.5);
                p.line_to(14.0, 3.5);
                p.line_to(18.0, 7.5);
                p.line_to(18.0, 20.5);
                p.line_to(6.5, 20.5);
                p.close();
                p.move_to(14.0, 3.5);
                p.line_to(14.0, 7.5);
                p.line_to(18.0, 7.5);
                p.move_to(9.0, 11.5);
                p.line_to(15.5, 11.5);
                p.move_to(9.0, 14.8);
                p.line_to(15.5, 14.8);
                p.move_to(9.0, 18.0);
                p.line_to(13.0, 18.0);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Pin => {
                p.move_to(15.0, 4.0);
                p.line_to(20.0, 9.0);
                p.line_to(16.0, 11.5);
                p.line_to(14.5, 16.0);
                p.line_to(8.0, 9.5);
                p.line_to(12.5, 8.0);
                p.close();
                p.move_to(11.0, 13.0);
                p.line_to(4.5, 19.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::Search => {
                p.push_circle(10.5, 10.5, 6.2);
                p.move_to(15.2, 15.2);
                p.line_to(20.0, 20.0);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Play => {
                p.move_to(7.5, 5.0);
                p.line_to(19.5, 12.0);
                p.line_to(7.5, 19.0);
                p.close();
                if let Some(path) = p.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            Self::ZoomIn => {
                p.push_circle(10.5, 10.5, 6.2);
                p.move_to(15.2, 15.2);
                p.line_to(20.0, 20.0);
                p.move_to(10.5, 7.5);
                p.line_to(10.5, 13.5);
                p.move_to(7.5, 10.5);
                p.line_to(13.5, 10.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::ZoomOut => {
                p.push_circle(10.5, 10.5, 6.2);
                p.move_to(15.2, 15.2);
                p.line_to(20.0, 20.0);
                p.move_to(7.5, 10.5);
                p.line_to(13.5, 10.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::RotateCw => {
                p.move_to(18.5, 12.0);
                p.cubic_to(18.5, 15.8, 15.5, 18.8, 11.7, 18.8);
                p.cubic_to(7.9, 18.8, 5.0, 15.8, 5.0, 12.0);
                p.cubic_to(5.0, 8.2, 7.9, 5.2, 11.7, 5.2);
                p.cubic_to(14.2, 5.2, 16.4, 6.4, 17.6, 8.4);
                p.move_to(18.5, 4.5);
                p.line_to(18.2, 8.8);
                p.line_to(14.0, 8.2);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
            Self::ChevronLeft => {
                p.move_to(14.5, 5.5);
                p.line_to(8.0, 12.0);
                p.line_to(14.5, 18.5);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::ChevronRight => {
                p.move_to(9.5, 5.5);
                p.line_to(16.0, 12.0);
                p.line_to(9.5, 18.5);
                stroke_into(&mut pixmap, p, &paint, &stroke, transform);
            }
            Self::Image => {
                p.move_to(4.0, 5.0);
                p.line_to(20.0, 5.0);
                p.line_to(20.0, 19.0);
                p.line_to(4.0, 19.0);
                p.close();
                p.move_to(4.5, 16.0);
                p.line_to(9.5, 11.5);
                p.line_to(13.5, 15.0);
                p.line_to(16.5, 12.5);
                p.line_to(19.5, 16.0);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
                let mut sun = PathBuilder::new();
                sun.push_circle(9.0, 9.0, 1.4);
                if let Some(path) = sun.finish() {
                    pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
                }
            }
            Self::ExternalLink => {
                p.move_to(14.0, 4.5);
                p.line_to(19.5, 4.5);
                p.line_to(19.5, 10.0);
                p.move_to(19.5, 4.5);
                p.line_to(11.0, 13.0);
                p.move_to(10.5, 6.5);
                p.line_to(5.0, 6.5);
                p.line_to(5.0, 19.0);
                p.line_to(17.5, 19.0);
                p.line_to(17.5, 13.5);
                stroke_into(&mut pixmap, p, &paint, &thin_stroke, transform);
            }
        }

        // Convert premultiplied tiny-skia RGBA to straight RGBA8 for standard ALPHA_BLENDING.
        let mut out = pixmap.take();
        for px in out.chunks_exact_mut(4) {
            let a = px[3];
            if a > 0 && a < 255 {
                px[0] = ((u16::from(px[0]) * 255) / u16::from(a)).min(255) as u8;
                px[1] = ((u16::from(px[1]) * 255) / u16::from(a)).min(255) as u8;
                px[2] = ((u16::from(px[2]) * 255) / u16::from(a)).min(255) as u8;
            }
        }
        out
    }
}

fn stroke_into(
    pixmap: &mut Pixmap,
    pb: PathBuilder,
    paint: &Paint<'_>,
    stroke: &Stroke,
    transform: Transform,
) {
    if let Some(path) = pb.finish() {
        pixmap.stroke_path(&path, paint, stroke, transform, None);
    }
}
