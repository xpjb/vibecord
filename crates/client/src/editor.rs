//! Thin paint-walk wrapper over `sanscale::edit::Field` for Vibecord.

use crate::render::{Layer, Renderer, color, intersect};
use sanscale::edit::{Field, FieldView, Handle};
use sanscale::{Align, Draw, FontChainHandle, Rect, Style, TextService, Vec2};
use std::ops::{Deref, DerefMut, Range};

const MAX_TEXT_BYTES: usize = 32 * 1024;

pub struct Editor(pub Field);

impl Deref for Editor {
    type Target = Field;
    fn deref(&self) -> &Field {
        &self.0
    }
}

impl DerefMut for Editor {
    fn deref_mut(&mut self) -> &mut Field {
        &mut self.0
    }
}

impl Editor {
    fn configured(mut field: Field) -> Self {
        field.max_bytes = MAX_TEXT_BYTES;
        Self(field)
    }

    pub fn multi(value: impl Into<String>) -> Self {
        Self::configured(Field::multi(value))
    }

    pub fn single(value: impl Into<String>) -> Self {
        Self::configured(Field::single(value))
    }

    pub fn composer(value: impl Into<String>) -> Self {
        Self::configured(Field::composer(value))
    }

    pub fn set(&mut self, value: impl Into<String>) {
        self.0.set_text(value);
    }

    pub fn selected(&self) -> &str {
        self.0.selected_text()
    }

    pub fn undo(&mut self, redo: bool) -> bool {
        if redo { self.0.redo() } else { self.0.undo() }
    }

    pub fn utf16_offsets(&self) -> (usize, usize) {
        let s = self.0.utf16_state();
        (s.anchor, s.focus)
    }

    pub fn utf16_state(&self) -> (usize, usize, usize, Option<Range<usize>>) {
        let s = self.0.utf16_state();
        (
            s.len,
            s.anchor,
            s.focus,
            s.composing_start.zip(s.composing_end).map(|(a, b)| a..b),
        )
    }

    pub fn read_utf16(&self, range: Range<usize>) -> Option<String> {
        self.0.read_utf16(range).map(|(_, s)| s)
    }

    pub fn apply_utf16_edit(
        &mut self,
        replace: Option<(Range<usize>, &str)>,
        anchor_u16: usize,
        focus_u16: usize,
        composition_u16: Option<Range<usize>>,
    ) -> bool {
        self.0
            .apply_utf16_strict(replace, (anchor_u16, focus_u16), composition_u16)
            .is_some()
    }

    pub fn sync_from_web_ime(
        &mut self,
        text: &str,
        anchor_u16: usize,
        focus_u16: usize,
        comp_start_u16: Option<usize>,
        comp_end_u16: Option<usize>,
    ) -> bool {
        self.0
            .sync_web_mirror(text, anchor_u16, focus_u16, comp_start_u16.zip(comp_end_u16).map(|(a, b)| a..b))
    }

    pub fn mouse_drag(&mut self, text: &mut TextService, chain: FontChainHandle, point: Vec2) {
        if let Some(view) = self.0.view {
            let inner = view.inner();
            let step = |p: f32, start: f32, extent: f32| {
                if p < start {
                    (p - start).max(-40.0) * 0.35
                } else if p > start + extent {
                    (p - start - extent).min(40.0) * 0.35
                } else {
                    0.0
                }
            };
            let dx = step(point.x, inner.x, inner.width);
            let dy = step(point.y, inner.y, inner.height);
            if dx != 0.0 {
                let _ = self.0.wheel(text, chain, dx, true);
            }
            if dy != 0.0 && !self.0.single_line {
                let _ = self.0.wheel(text, chain, dy, false);
            }
        }
        self.0.mouse_drag(text, chain, point);
    }

    pub fn height(
        &mut self,
        renderer: &mut Renderer,
        width: f32,
        size: f32,
        min_h: f32,
        max_h: f32,
    ) -> f32 {
        let inner = FieldView {
            rect: Rect::new(0.0, 0.0, width.max(40.0), min_h),
            size,
            secret: false,
        }
        .inner();
        let text_h = self
            .0
            .block(&mut renderer.text, renderer.ui_regular, inner.width, size, false)
            .map_or(0.0, |b| renderer.text.measure(b).height_em() * size);
        (text_h + size * 1.15).clamp(min_h, max_h)
    }

    pub fn selection_handles(&self, text: &TextService) -> Vec<(bool, Rect, Rect)> {
        self.0
            .selection_handles(text)
            .into_iter()
            .flatten()
            .map(|h| (h.handle == Handle::Start, h.stem, h.knob))
            .collect()
    }

    pub fn draw(
        &mut self,
        renderer: &mut Renderer,
        layer: &mut Layer,
        rect: Rect,
        size: f32,
        focused: bool,
        placeholder: &str,
        clip: Rect,
    ) {
        let s = (size / 13.5).max(0.8);
        layer.rounded(rect, [8.0 * s; 4], color(if focused { 0x4ca6d6 } else { 0x293446 }), clip);
        let frame = Rect::new(rect.x + 1.0, rect.y + 1.0, rect.width - 2.0, rect.height - 2.0);
        layer.rounded(frame, [7.0 * s; 4], color(0x0e131b), clip);

        let view = FieldView { rect, size, secret: false };
        self.0.set_view(view);
        let inner = view.inner();
        let text_clip = intersect(inner, clip);

        if self.0.text.is_empty() && !self.0.has_preedit() && !placeholder.is_empty() {
            let p_style = Style {
                chain: renderer.ui_regular,
                wrap_em: (!self.0.single_line && !self.0.center_one_line)
                    .then_some((inner.width / size).max(1.0)),
                align: Align::Left,
                line_spacing: 1.2,
            };
            if let Some(p_block) = renderer.text.shape_transient(placeholder, &p_style) {
                let p_layout = renderer.text.measure(p_block);
                let py = if self.0.single_line || self.0.center_one_line {
                    inner.y + ((inner.height - p_layout.height_em() * size) * 0.5).max(0.0)
                } else {
                    inner.y
                };
                layer.draws.push(Draw {
                    block: p_block,
                    at: Vec2::new(inner.x, py),
                    size,
                    color: color(0x627288),
                    clip: Some(text_clip),
                    paint: None,
                });
            }
        }

        if let Some(block) = self.0.prepare_view(&mut renderer.text, renderer.ui_regular, true) {
            let layout = renderer.text.measure(block);
            let caret = layout.caret_rect(self.0.placed(layout, false));
            let origin = self.0.origin(layout, view);

            if focused {
                let sel = self.0.selection_display_range(false);
                if !sel.is_empty() {
                    for span in layout.selection(sel) {
                        layer.rect(
                            Rect::new(
                                origin.x + span.x_em * size,
                                origin.y + span.y_em * size,
                                span.width_em * size,
                                span.height_em * size,
                            ),
                            color(0x245773),
                            text_clip,
                        );
                    }
                }
            }
            if let Some(comp) = self.0.composition_display_range(false) {
                for span in layout.selection(comp) {
                    layer.rect(
                        Rect::new(
                            origin.x + span.x_em * size,
                            origin.y + (span.y_em + span.height_em) * size - 2.0,
                            span.width_em * size,
                            1.5,
                        ),
                        color(0x67d4ff),
                        text_clip,
                    );
                }
            }
            if !self.0.text.is_empty() || self.0.has_preedit() {
                layer.draws.push(Draw {
                    block,
                    at: origin,
                    size,
                    color: color(0xe6eef8),
                    clip: Some(text_clip),
                    paint: None,
                });
            }
            if focused && !self.0.preedit_hides_caret() {
                layer.rect(
                    Rect::new(
                        origin.x + caret.x_em * size,
                        origin.y + caret.y_em * size,
                        1.5 * s,
                        caret.height_em * size,
                    ),
                    color(0x67d4ff),
                    text_clip,
                );
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::render::FontPack;

    struct Fixture {
        text: TextService,
        chain: FontChainHandle,
    }

    impl Fixture {
        fn new() -> Self {
            let fonts = FontPack::load_native().expect("load native test font");
            let mut text = TextService::new();
            let font = text.map_font(fonts.sans, 0).unwrap();
            let chain = text.register_chain(&[font]).unwrap();
            Self { text, chain }
        }

        fn view(&mut self, editor: &mut Editor, w: f32, h: f32) {
            editor.0.view = Some(FieldView {
                rect: Rect::new(0.0, 0.0, w, h),
                size: 16.0,
                secret: false,
            });
            editor.0.prepare_view(&mut self.text, self.chain, true).unwrap();
        }

        fn key(&mut self, editor: &mut Editor, key: &str, ctrl: bool, shift: bool) -> bool {
            editor.key(&mut self.text, self.chain, key, ctrl, shift)
        }
    }

    #[test]
    fn caret_visual_x_matches_logical_position_and_click_hit_tests_accurately() {
        let mut f = Fixture::new();
        let mut e = Editor::single("hello world");
        f.view(&mut e, 400.0, 36.0);

        let end_rect = e.ime_rect(&f.text).unwrap();
        f.key(&mut e, "Home", false, false);
        assert_eq!(e.caret_byte(), 0);
        let start_rect = e.ime_rect(&f.text).unwrap();
        assert!(end_rect.x > start_rect.x + 30.0);

        for _ in 0..5 {
            f.key(&mut e, "ArrowRight", false, false);
        }
        assert_eq!(e.caret_byte(), 5);
        let mid_rect = e.ime_rect(&f.text).unwrap();
        assert!(mid_rect.x > start_rect.x && mid_rect.x < end_rect.x);

        e.mouse_down(&mut f.text, f.chain, Vec2::new(mid_rect.x, mid_rect.y + mid_rect.height * 0.5), 1, false);
        assert_eq!(e.caret_byte(), 5);

        e.replace(",");
        assert_eq!(e.text, "hello, world");
        assert_eq!(e.caret_byte(), 6);
    }

    #[test]
    fn select_all_word_jump_delete_cut_and_undo_redo() {
        let mut f = Fixture::new();
        let mut e = Editor::single("alpha beta_gamma delta");
        f.view(&mut e, 400.0, 36.0);

        f.key(&mut e, "a", true, false);
        assert_eq!(e.selected(), "alpha beta_gamma delta");
        f.key(&mut e, "ArrowLeft", false, false);
        assert_eq!(e.caret_byte(), 0);
        f.key(&mut e, "ArrowRight", true, false);
        assert_eq!(e.caret_byte(), 5);
        f.key(&mut e, "ArrowRight", true, true);
        assert_eq!(e.selected(), " beta_gamma");
        assert_eq!(e.cut().as_deref(), Some(" beta_gamma"));
        assert_eq!(e.text, "alpha delta");

        assert!(f.key(&mut e, "z", true, false));
        assert_eq!(e.text, "alpha beta_gamma delta");
        assert!(f.key(&mut e, "y", true, false));
        assert_eq!(e.text, "alpha delta");

        f.key(&mut e, "End", false, false);
        assert!(f.key(&mut e, "Backspace", true, false));
        assert_eq!(e.text, "alpha ");
    }

    #[test]
    fn double_and_triple_click_and_multiline_up_down_goal_x() {
        let mut f = Fixture::new();
        let mut e = Editor::multi("abcdefghij\nab\nabcdefghij");
        f.view(&mut e, 500.0, 200.0);

        f.key(&mut e, "Home", true, false);
        for _ in 0..8 {
            f.key(&mut e, "ArrowRight", false, false);
        }
        assert_eq!(e.caret_byte(), 8);
        f.key(&mut e, "ArrowDown", false, false);
        assert_eq!(e.caret_byte(), 13);
        f.key(&mut e, "ArrowDown", false, false);
        assert_eq!(e.caret_byte(), 22);

        let mut single = Editor::single("one two three");
        f.view(&mut single, 400.0, 36.0);
        single.0.state.caret.byte_index = 5;
        let pt = single.ime_rect(&f.text).unwrap();
        let hit_pt = Vec2::new(pt.x + 2.0, pt.y + pt.height * 0.5);
        single.mouse_down(&mut f.text, f.chain, hit_pt, 2, false);
        assert_eq!(single.selected(), "two");
        single.mouse_down(&mut f.text, f.chain, hit_pt, 3, false);
        assert_eq!(single.selected(), "one two three");
    }

    #[test]
    fn empty_editor_has_valid_caret_at_inner_start() {
        let mut f = Fixture::new();
        let mut e = Editor::single("");
        f.view(&mut e, 300.0, 36.0);
        let caret = e.ime_rect(&f.text).expect("empty editor should still place a caret");
        assert!(caret.x >= 10.0 && caret.x < 16.0);
        assert!(caret.height > 10.0);
    }

    #[test]
    fn horizontal_scroll_follows_caret_in_narrow_single_line() {
        let mut f = Fixture::new();
        let mut e = Editor::single("this_is_a_very_long_handle_or_invite_code_0123456789");
        f.view(&mut e, 120.0, 36.0);
        assert!(e.scroll.x > 0.0);
        f.key(&mut e, "Home", false, false);
        f.view(&mut e, 120.0, 36.0);
        assert_eq!(e.scroll.x, 0.0);
    }

    #[test]
    fn android_utf16_composing_autocorrect_replaces_without_doubling() {
        let mut e = Editor::composer("");
        assert!(e.apply_utf16_edit(Some((0..0, "Theres")), 6, 6, Some(0..6)));
        assert_eq!(e.text, "Theres");
        assert_eq!(e.utf16_state(), (6, 6, 6, Some(0..6)));

        assert!(e.apply_utf16_edit(Some((0..6, "There's ")), 8, 8, None));
        assert_eq!(e.text, "There's ");
        assert_eq!(e.utf16_state(), (8, 8, 8, None));

        assert!(e.apply_utf16_edit(Some((8..8, "😀")), 10, 10, None));
        assert_eq!(e.text, "There's 😀");
        assert_eq!(e.read_utf16(8..10).as_deref(), Some("😀"));
    }

    #[test]
    fn web_ime_mirror_autocorrect_is_idempotent_and_never_doubles() {
        let mut e = Editor::composer("");
        assert!(e.sync_from_web_ime("Theres", 6, 6, Some(0), Some(6)));
        assert_eq!(e.text, "Theres");
        assert_eq!(e.state.composing, Some(0..6));

        assert!(e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert!(!e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert_eq!(e.text, "There's ");
        assert_eq!(e.caret_byte(), 8);
        assert_eq!(e.state.composing, None);

        assert!(e.sync_from_web_ime("hi 😀 ok", 5, 5, None, None));
        assert_eq!(e.caret_byte(), "hi 😀".len());
    }
}
