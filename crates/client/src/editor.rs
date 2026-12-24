//! Shared single-line and multiline text editor backed by `sanscale::edit`
//! (`EditState`, `UndoStack`, `StoreWords`, `handles`, `grab_handle`).

use crate::render::{Layer, Renderer, color, intersect};
use sanscale::edit::{
    EditState, Handle, StoreWords, TextStore, UndoStack, grab_handle, handles,
};
use sanscale::{
    Align, Caret, Draw, FontChainHandle, Layout, Motion, Rect, ShapedHandle, Style, TextService,
    Vec2, WordBoundaries,
};
use std::{borrow::Cow, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

const MAX_TEXT_BYTES: usize = 32 * 1024;
const MAX_UNDO: usize = 64;

struct Composition {
    text: String,
    cursor: Option<Range<usize>>,
    replace: Range<usize>,
}

#[derive(Clone, Copy)]
struct View {
    rect: Rect,
    size: f32,
}

impl View {
    fn inner(self) -> Rect {
        let horizontal = self.size * 0.75;
        let vertical = horizontal.min(((self.rect.height - 2.0 * self.size) / 2.0).max(0.0));
        Rect::new(
            self.rect.x + horizontal,
            self.rect.y + vertical,
            (self.rect.width - horizontal * 2.0).max(1.0),
            (self.rect.height - vertical * 2.0).max(1.0),
        )
    }
}

#[derive(Clone, Copy)]
enum SelectionUnit {
    Word,
    Paragraph,
}

struct CachedLayout {
    style: Style,
    block: ShapedHandle,
}

pub struct Editor {
    pub value: String,
    pub single_line: bool,
    center_one_line: bool,
    state: EditState,
    undo: UndoStack,
    mouse_selection: Option<(Range<usize>, SelectionUnit)>,
    after_edit: bool,
    composition: Option<Composition>,
    layout: Option<CachedLayout>,
    view: Option<View>,
    scroll: Vec2,
    follow_caret: bool,
}

impl Editor {
    pub fn multi(value: impl Into<String>) -> Self {
        let value = normalize(&value.into(), false);
        let end = value.len();
        let mut state = EditState::new();
        state.caret.byte_index = end;
        Self {
            value,
            single_line: false,
            center_one_line: false,
            state,
            undo: UndoStack::new(MAX_UNDO),
            mouse_selection: None,
            after_edit: true,
            composition: None,
            layout: None,
            view: None,
            scroll: Vec2::new(0.0, 0.0),
            follow_caret: true,
        }
    }

    pub fn single(value: impl Into<String>) -> Self {
        let raw = value.into();
        Self {
            single_line: true,
            ..Self::multi(normalize(&raw, true))
        }
    }

    pub fn composer(value: impl Into<String>) -> Self {
        Self {
            center_one_line: true,
            ..Self::multi(value)
        }
    }

    pub fn clear(&mut self) {
        self.set("");
    }

    pub fn set(&mut self, value: impl Into<String>) {
        self.value = normalize(&value.into(), self.single_line);
        let end = self.value.len();
        self.state.caret = Caret {
            byte_index: end,
            line_index: 0,
        };
        self.state.anchor = None;
        self.state.goal = None;
        self.state.composing = None;
        self.state.bump_ime_rev();
        self.mouse_selection = None;
        self.after_edit = true;
        self.composition = None;
        self.undo.clear();
        self.layout = None;
        self.scroll = Vec2::new(0.0, 0.0);
        self.follow_caret = true;
    }

    pub fn range(&self) -> Range<usize> {
        self.state
            .selection()
            .unwrap_or(self.state.caret.byte_index..self.state.caret.byte_index)
    }

    pub fn selected(&self) -> &str {
        &self.value[self.range()]
    }

    pub fn caret_byte(&self) -> usize {
        self.state.caret.byte_index
    }

    pub fn anchor_byte(&self) -> usize {
        self.state.anchor.unwrap_or(self.state.caret.byte_index)
    }

    pub fn select_all(&mut self) {
        self.mouse_selection = None;
        self.state.select_all(&self.value, None);
        self.after_edit = true;
        self.follow_caret = true;
    }

    pub fn cut(&mut self) -> Option<String> {
        let range = self.range();
        if range.is_empty() {
            return None;
        }
        let copied = self.value[range.clone()].to_owned();
        self.replace_range(range, "");
        Some(copied)
    }

    pub fn composing(&self) -> bool {
        self.composition.is_some()
    }

    pub fn preedit(&mut self, text: String, cursor: Option<(usize, usize)>) {
        self.mouse_selection = None;
        self.state.composing = None;
        if text.is_empty() {
            self.composition = None;
        } else {
            let replace = self
                .composition
                .as_ref()
                .map_or_else(|| self.range(), |c| c.replace.clone());
            let cursor = cursor.map(|(a, b)| {
                let map = |at| normalize(&text[..char_boundary(&text, at)], self.single_line).len();
                map(a)..map(b)
            });
            self.composition = Some(Composition {
                text: normalize(&text, self.single_line),
                cursor,
                replace,
            });
        }
        self.layout = None;
        self.state.goal = None;
        self.follow_caret = true;
    }

    pub fn replace(&mut self, value: &str) -> bool {
        let range = self
            .composition
            .as_ref()
            .map_or_else(|| self.range(), |c| c.replace.clone());
        self.replace_range(range, value)
    }

    fn replace_range(&mut self, range: Range<usize>, value: &str) -> bool {
        self.mouse_selection = None;
        let value = normalize(value, self.single_line);
        if self.value.len() - range.len() + value.len() > MAX_TEXT_BYTES {
            return false;
        }
        let changed = self.value[range.clone()] != value;
        if changed {
            self.undo
                .record_replace(&mut self.value, &mut self.state, range.clone(), &value);
        } else {
            let inserted_end = range.start + value.len();
            self.state.caret.byte_index = inserted_end;
            self.state.anchor = None;
            self.state.composing = None;
            self.state.goal = None;
        }
        let inserted_end = self.state.caret.byte_index;
        self.state.caret.byte_index = self
            .value
            .grapheme_indices(true)
            .map(|(at, _)| at)
            .find(|&at| at >= inserted_end)
            .unwrap_or(self.value.len());
        self.composition = None;
        self.layout = None;
        self.after_edit = true;
        self.follow_caret = true;
        changed
    }

    pub fn utf16_offsets(&self) -> (usize, usize) {
        let s = self.state.read_utf16_state(&self.value);
        (s.anchor, s.focus)
    }

    pub fn utf16_state(&self) -> (usize, usize, usize, Option<Range<usize>>) {
        let s = self.state.read_utf16_state(&self.value);
        (
            s.len,
            s.anchor,
            s.focus,
            s.composing_start.zip(s.composing_end).map(|(a, b)| a..b),
        )
    }

    pub fn read_utf16(&self, range: Range<usize>) -> Option<String> {
        if range.start > range.end || range.end > self.value.utf16_len() {
            return None;
        }
        Some(self.state.read_utf16(&self.value, range).1)
    }

    pub fn apply_utf16_edit(
        &mut self,
        replace: Option<(Range<usize>, &str)>,
        anchor_u16: usize,
        focus_u16: usize,
        composition_u16: Option<Range<usize>>,
    ) -> bool {
        self.mouse_selection = None;
        let normalized = match replace {
            Some((r, text)) => {
                if r.start > r.end || r.end > self.value.utf16_len() {
                    return false;
                }
                let start = self.value.utf16_to_byte(r.start);
                let end = self.value.utf16_to_byte(r.end);
                let clean = normalize(text, self.single_line);
                if self.value.len() - (end - start) + clean.len() > MAX_TEXT_BYTES {
                    return false;
                }
                Some((r, clean))
            }
            None => None,
        };
        let rep_ref = normalized.as_ref().map(|(r, s)| (r.clone(), s.as_str()));
        let before = self.value.clone();
        let before_caret = self.state.caret.byte_index;
        let before_anchor = self.state.anchor;
        let changed = self.state.apply_utf16_edit(
            &mut self.value,
            rep_ref,
            composition_u16,
            Some((anchor_u16, focus_u16)),
        );
        if changed && self.state.composing.is_none() {
            let mut tmp_state = EditState::new();
            tmp_state.caret.byte_index = before_caret;
            tmp_state.anchor = before_anchor;
            let mut tmp = before;
            let n = tmp.len();
            self.undo
                .record_replace(&mut tmp, &mut tmp_state, 0..n, &self.value);
        }
        self.composition = None;
        self.layout = None;
        self.after_edit = true;
        self.follow_caret = true;
        true
    }

    pub fn sync_from_web_ime(
        &mut self,
        text: &str,
        anchor_u16: usize,
        focus_u16: usize,
        comp_start_u16: Option<usize>,
        comp_end_u16: Option<usize>,
    ) -> bool {
        self.mouse_selection = None;
        let clean = normalize(text, self.single_line);
        if clean.len() > MAX_TEXT_BYTES {
            return false;
        }
        let comp = comp_start_u16.zip(comp_end_u16).map(|(a, b)| a..b);
        let before = self.value.clone();
        let before_caret = self.state.caret.byte_index;
        let before_anchor = self.state.anchor;
        let changed = self.state.sync_web_mirror(
            &mut self.value,
            &clean,
            anchor_u16,
            focus_u16,
            comp,
        );
        if changed && comp_start_u16.is_none() {
            let mut tmp_state = EditState::new();
            tmp_state.caret.byte_index = before_caret;
            tmp_state.anchor = before_anchor;
            let mut tmp = before;
            let n = tmp.len();
            self.undo
                .record_replace(&mut tmp, &mut tmp_state, 0..n, &self.value);
        }
        self.composition = None;
        self.layout = None;
        self.after_edit = true;
        self.follow_caret = true;
        changed
    }

    pub fn undo(&mut self, redo: bool) -> bool {
        let ok = if redo {
            self.undo.redo(&mut self.value, &mut self.state)
        } else {
            self.undo.undo(&mut self.value, &mut self.state)
        };
        if !ok {
            return false;
        }
        self.composition = None;
        self.layout = None;
        self.after_edit = false;
        self.follow_caret = true;
        true
    }

    fn display(&self) -> (Cow<'_, str>, usize) {
        match &self.composition {
            Some(c) => (
                Cow::Owned(format!(
                    "{}{}{}",
                    &self.value[..c.replace.start],
                    c.text,
                    &self.value[c.replace.end..]
                )),
                c.replace.start + c.cursor.as_ref().map_or(c.text.len(), |r| r.end),
            ),
            None => (Cow::Borrowed(&self.value), self.state.caret.byte_index),
        }
    }

    fn placed(&self, layout: &Layout) -> Caret {
        if self.composition.is_some() {
            let (_, byte) = self.display();
            layout.caret_after_edit(byte)
        } else if self.after_edit {
            layout.caret_after_edit(self.state.caret.byte_index)
        } else {
            layout.clamp_caret(self.state.caret)
        }
    }

    fn block(
        &mut self,
        text: &mut TextService,
        chain: FontChainHandle,
        width: f32,
        size: f32,
    ) -> Option<ShapedHandle> {
        let style = Style {
            chain,
            wrap_em: (!self.single_line).then_some((width / size).max(1.0)),
            align: Align::Left,
            line_spacing: 1.2,
        };
        if let Some(cached) = &self.layout
            && cached.style == style
            && text.measure(cached.block).line_count() > 0
        {
            return Some(cached.block);
        }
        let (display, _) = self.display();
        let block = text.shape_transient(&display, &style)?;
        drop(display);
        self.layout = Some(CachedLayout { style, block });
        if self.composition.is_none() {
            self.state.caret.line_index = self.placed(text.measure(block)).line_index;
            self.after_edit = false;
        }
        self.follow_caret = true;
        Some(block)
    }

    fn prepare_view(
        &mut self,
        text: &mut TextService,
        chain: FontChainHandle,
        follow: bool,
    ) -> Option<ShapedHandle> {
        let view = self.view?;
        let block = self.block(text, chain, view.inner().width, view.size)?;
        let layout = text.measure(block);
        self.clamp_scroll(layout, view);
        if follow && self.follow_caret {
            let caret = layout.caret_rect(self.placed(layout));
            self.scroll.x = reveal(
                self.scroll.x,
                caret.x_em,
                1.5 / view.size,
                view.inner().width / view.size,
            );
            self.scroll.y = reveal(
                self.scroll.y,
                caret.y_em,
                caret.height_em,
                view.inner().height / view.size,
            );
            self.clamp_scroll(layout, view);
            self.follow_caret = false;
        }
        Some(block)
    }

    fn clamp_scroll(&mut self, layout: &Layout, view: View) {
        self.scroll.x = self.scroll.x.clamp(
            0.0,
            (layout.width_em() + 1.5 / view.size - view.inner().width / view.size).max(0.0),
        );
        self.scroll.y = self
            .scroll
            .y
            .clamp(0.0, (layout.height_em() - view.inner().height / view.size).max(0.0));
    }

    fn origin(&self, layout: &Layout, view: View) -> Vec2 {
        let inner = view.inner();
        let center = if self.single_line || (self.center_one_line && layout.line_count() == 1) {
            ((inner.height - layout.height_em() * view.size) * 0.5).max(0.0)
        } else {
            0.0
        };
        Vec2::new(
            inner.x - self.scroll.x * view.size,
            inner.y + center - self.scroll.y * view.size,
        )
    }

    fn place(&mut self, caret: Caret, extend: bool) {
        let caret = Caret {
            byte_index: char_boundary(&self.value, caret.byte_index),
            ..caret
        };
        self.state.place(caret, extend);
        self.after_edit = false;
        self.follow_caret = true;
    }

    pub fn key(
        &mut self,
        text: &mut TextService,
        chain: FontChainHandle,
        key: &str,
        ctrl: bool,
        shift: bool,
    ) -> bool {
        if self.composing() {
            return false;
        }
        self.mouse_selection = None;
        self.state.composing = None;
        match key {
            "a" | "A" if ctrl => {
                self.select_all();
                return false;
            }
            "z" | "Z" if ctrl => return self.undo(shift),
            "y" | "Y" if ctrl => return self.undo(true),
            "Space" if !ctrl => return self.replace(" "),
            "Enter" => return self.replace("\n"),
            "Tab" => return self.replace("    "),
            _ => {}
        }

        let selection = self.range();
        let deleting = matches!(key, "Backspace" | "Delete");
        if deleting && !selection.is_empty() {
            return self.replace("");
        }
        if deleting && !ctrl {
            let byte = self.state.caret.byte_index;
            let range = if key == "Backspace" {
                self.value[..byte]
                    .grapheme_indices(true)
                    .next_back()
                    .map_or(byte, |(at, _)| at)..byte
            } else {
                byte..self.value[byte..]
                    .graphemes(true)
                    .next()
                    .map_or(byte, |g| byte + g.len())
            };
            return self.replace_range(range, "");
        }

        let Some(view) = self.view else {
            return self.key_without_view(key, ctrl, shift);
        };
        let Some(block) = self.prepare_view(text, chain, false) else {
            return self.key_without_view(key, ctrl, shift);
        };
        let layout = text.measure(block);
        let caret = self.placed(layout);
        self.state.caret = caret;
        let page = (view.inner().height / view.size / layout.caret_rect(caret).height_em.max(0.01))
            .floor()
            .max(1.0) as usize;
        let motion = match key {
            "ArrowLeft" | "Backspace" => {
                if ctrl {
                    Motion::WordLeft
                } else {
                    Motion::Left
                }
            }
            "ArrowRight" | "Delete" => {
                if ctrl {
                    Motion::WordRight
                } else {
                    Motion::Right
                }
            }
            "ArrowUp" => Motion::Up,
            "ArrowDown" => Motion::Down,
            "Home" => {
                if ctrl {
                    Motion::DocStart
                } else {
                    Motion::Home
                }
            }
            "End" => {
                if ctrl {
                    Motion::DocEnd
                } else {
                    Motion::End
                }
            }
            "PageUp" => Motion::PageUp(page),
            "PageDown" => Motion::PageDown(page),
            _ => return false,
        };

        if deleting {
            let next =
                layout.caret_move(caret, motion, &mut self.state.goal, &StoreWords(&self.value));
            let byte = char_boundary(&self.value, next.byte_index);
            self.replace_range(
                byte.min(self.state.caret.byte_index)..byte.max(self.state.caret.byte_index),
                "",
            )
        } else {
            self.state.move_caret(&self.value, layout, motion, shift);
            self.after_edit = false;
            self.follow_caret = true;
            false
        }
    }

    fn key_without_view(&mut self, key: &str, ctrl: bool, shift: bool) -> bool {
        let byte = self.state.caret.byte_index;
        let words = StoreWords(&self.value);
        let target = match key {
            "ArrowLeft" | "Backspace" => {
                if ctrl {
                    words.prev_word(byte).unwrap_or(0)
                } else {
                    self.value[..byte]
                        .grapheme_indices(true)
                        .next_back()
                        .map_or(0, |(at, _)| at)
                }
            }
            "ArrowRight" | "Delete" => {
                if ctrl {
                    words.next_word(byte).unwrap_or(self.value.len())
                } else {
                    self.value[byte..]
                        .graphemes(true)
                        .next()
                        .map_or(self.value.len(), |g| byte + g.len())
                }
            }
            "Home" => 0,
            "End" => self.value.len(),
            _ => return false,
        };
        if matches!(key, "Backspace" | "Delete") {
            self.replace_range(target.min(byte)..target.max(byte), "")
        } else {
            if shift {
                if self.state.anchor.is_none() {
                    self.state.anchor = Some(self.state.caret.byte_index);
                }
            } else {
                self.state.anchor = None;
            }
            self.state.caret.byte_index = target;
            if self.state.anchor == Some(target) {
                self.state.anchor = None;
            }
            self.after_edit = true;
            self.follow_caret = true;
            false
        }
    }

    pub fn hit(&mut self, text: &mut TextService, chain: FontChainHandle, point: Vec2, extend: bool) {
        self.mouse_selection = None;
        self.state.composing = None;
        if self.composing() {
            self.preedit(String::new(), None);
        }
        let Some(view) = self.view else {
            return;
        };
        let Some(block) = self.prepare_view(text, chain, false) else {
            return;
        };
        let layout = text.measure(block);
        let origin = self.origin(layout, view);
        if let Some(caret) = layout.hit_test(Vec2::new(
            (point.x - origin.x) / view.size,
            (point.y - origin.y) / view.size,
        )) {
            self.place(caret, extend);
        }
    }

    pub fn mouse_down(
        &mut self,
        text: &mut TextService,
        chain: FontChainHandle,
        point: Vec2,
        clicks: u8,
        shift: bool,
    ) {
        self.hit(text, chain, point, shift);
        let unit = match clicks {
            2 => SelectionUnit::Word,
            3.. => SelectionUnit::Paragraph,
            _ => return,
        };
        let Some(cached) = &self.layout else {
            return;
        };
        let layout = text.measure(cached.block);
        let range = self.unit_range(layout, unit);
        self.state.anchor = (range.start != range.end).then_some(range.start);
        self.place(layout.caret_at(range.end), true);
        self.mouse_selection = Some((range, unit));
    }

    fn unit_range(&self, layout: &Layout, unit: SelectionUnit) -> Range<usize> {
        let byte = self.state.caret.byte_index;
        let range = match unit {
            SelectionUnit::Paragraph => layout.select_paragraph_at(byte),
            SelectionUnit::Word => {
                let word = self
                    .value
                    .split_word_bound_indices()
                    .find(|(at, word)| *at <= byte && byte < at + word.len())
                    .or_else(|| self.value.split_word_bound_indices().next_back())
                    .map_or(byte..byte, |(at, word)| at..at + word.len());
                word
            }
        };
        char_boundary(&self.value, range.start)..char_boundary(&self.value, range.end)
    }

    pub fn mouse_drag(&mut self, text: &mut TextService, chain: FontChainHandle, point: Vec2) {
        if let Some(view) = self.view {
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
                let _ = self.wheel(text, chain, dx, true);
            }
            if dy != 0.0 && !self.single_line {
                let _ = self.wheel(text, chain, dy, false);
            }
        }
        let selection = self.mouse_selection.clone();
        self.hit(text, chain, point, true);
        let Some((origin, unit)) = selection else {
            return;
        };
        let Some(cached) = &self.layout else {
            return;
        };
        let layout = text.measure(cached.block);
        let range = self.unit_range(layout, unit);
        let end = if range.start < origin.start {
            self.state.anchor = Some(origin.end);
            range.start
        } else {
            self.state.anchor = Some(origin.start);
            range.end.max(origin.end)
        };
        self.place(layout.caret_at(end), true);
        self.mouse_selection = Some((origin, unit));
    }

    pub fn wheel(
        &mut self,
        text: &mut TextService,
        chain: FontChainHandle,
        amount: f32,
        horizontal: bool,
    ) -> bool {
        let Some(view) = self.view else {
            return false;
        };
        let Some(block) = self.prepare_view(text, chain, false) else {
            return false;
        };
        let before = self.scroll;
        if horizontal || self.single_line {
            self.scroll.x += amount / view.size;
        } else {
            self.scroll.y += amount / view.size;
        }
        self.clamp_scroll(text.measure(block), view);
        self.follow_caret = false;
        self.scroll != before
    }

    pub fn height(
        &mut self,
        renderer: &mut Renderer,
        width: f32,
        size: f32,
        min_h: f32,
        max_h: f32,
    ) -> f32 {
        let inner = View {
            rect: Rect::new(0.0, 0.0, width.max(40.0), min_h),
            size,
        }
        .inner();
        let text_h = self
            .block(&mut renderer.text, renderer.ui_regular, inner.width, size)
            .map_or(0.0, |b| renderer.text.measure(b).height_em() * size);
        (text_h + size * 1.15).clamp(min_h, max_h)
    }

    pub fn ime_rect(&self, text: &TextService) -> Option<Rect> {
        let view = self.view?;
        let layout = text.measure(self.layout.as_ref()?.block);
        let caret = layout.caret_rect(self.placed(layout));
        let origin = self.origin(layout, view);
        let inner = view.inner();
        Some(Rect::new(
            (origin.x + caret.x_em * view.size).clamp(inner.x, inner.x + inner.width),
            (origin.y + caret.y_em * view.size).clamp(inner.y, inner.y + inner.height),
            1.5,
            (caret.height_em * view.size).min(inner.height),
        ))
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
        layer.rounded(
            rect,
            [8.0 * s; 4],
            color(if focused { 0x4ca6d6 } else { 0x293446 }),
            clip,
        );
        let frame = Rect::new(rect.x + 1.0, rect.y + 1.0, rect.width - 2.0, rect.height - 2.0);
        layer.rounded(frame, [7.0 * s; 4], color(0x0e131b), clip);

        let view = View { rect, size };
        if self
            .view
            .is_none_or(|old| old.rect.width != rect.width || old.rect.height != rect.height || old.size != size)
        {
            self.follow_caret = true;
        }
        self.view = Some(view);
        let inner = view.inner();
        let text_clip = intersect(inner, clip);

        if self.value.is_empty() && self.composition.is_none() && !placeholder.is_empty() {
            let p_style = Style {
                chain: renderer.ui_regular,
                wrap_em: (!self.single_line && !self.center_one_line)
                    .then_some((inner.width / size).max(1.0)),
                align: Align::Left,
                line_spacing: 1.2,
            };
            if let Some(p_block) = renderer.text.shape_transient(placeholder, &p_style) {
                let p_layout = renderer.text.measure(p_block);
                let py = if self.single_line || self.center_one_line {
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

        if let Some(block) = self.prepare_view(&mut renderer.text, renderer.ui_regular, true) {
            let layout = renderer.text.measure(block);
            let caret = layout.caret_rect(self.placed(layout));
            let origin = self.origin(layout, view);

            if focused {
                let selection = if let Some(c) = &self.composition {
                    c.replace.start..c.replace.start
                } else {
                    self.range()
                };
                if !selection.is_empty() {
                    for span in layout.selection(selection) {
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

            let comp_underline = self
                .composition
                .as_ref()
                .map(|c| c.replace.start..c.replace.start + c.text.len())
                .or_else(|| self.state.composing.clone());
            if let Some(comp_range) = comp_underline {
                for span in layout.selection(comp_range) {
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

            if !self.value.is_empty() || self.composition.is_some() {
                layer.draws.push(Draw {
                    block,
                    at: origin,
                    size,
                    color: color(0xe6eef8),
                    clip: Some(text_clip),
                    paint: None,
                });
            }

            if focused && self.composition.as_ref().is_none_or(|c| c.cursor.is_some()) {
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

    pub fn selection_handles(&self, text: &TextService) -> Vec<(bool, Rect, Rect)> {
        let Some(range) = self.state.selection() else {
            return Vec::new();
        };
        if self.composing() {
            return Vec::new();
        }
        let Some(view) = self.view else {
            return Vec::new();
        };
        let Some(cached) = &self.layout else {
            return Vec::new();
        };
        let layout = text.measure(cached.block);
        let origin = self.origin(layout, view);
        let caret_px = |byte: usize| {
            let c = layout.caret_rect(layout.caret_after_edit(byte));
            Rect::new(
                origin.x + c.x_em * view.size,
                origin.y + c.y_em * view.size,
                1.5,
                c.height_em * view.size,
            )
        };
        let radius = (view.size * 0.475).clamp(6.0, 11.0);
        handles(
            caret_px(range.start),
            caret_px(range.end),
            view.inner(),
            radius,
            1.5,
        )
        .into_iter()
        .flatten()
        .map(|h| (h.handle == Handle::Start, h.stem, h.knob))
        .collect()
    }

    pub fn grab_selection_handle(&mut self, text: &TextService, point: Vec2) -> Option<Vec2> {
        let range = self.state.selection()?;
        if self.composing() {
            return None;
        }
        let view = self.view?;
        let cached = self.layout.as_ref()?;
        let layout = text.measure(cached.block);
        let origin = self.origin(layout, view);
        let caret_px = |byte: usize| {
            let c = layout.caret_rect(layout.caret_after_edit(byte));
            Rect::new(
                origin.x + c.x_em * view.size,
                origin.y + c.y_em * view.size,
                1.5,
                c.height_em * view.size,
            )
        };
        let radius = (view.size * 0.475).clamp(6.0, 11.0);
        let vis = handles(
            caret_px(range.start),
            caret_px(range.end),
            view.inner(),
            radius,
            1.5,
        );
        let (handle, offset) = grab_handle(point, &vis, view.size * 2.0)?;
        self.state.composing = None;
        self.state.anchor = Some(if handle == Handle::Start {
            range.end
        } else {
            range.start
        });
        self.state.caret.byte_index = if handle == Handle::Start {
            range.start
        } else {
            range.end
        };
        self.after_edit = true;
        self.follow_caret = false;
        self.state.goal = None;
        Some(offset)
    }
}

fn normalize(value: &str, single_line: bool) -> String {
    let cleaned = if single_line {
        value.replace(['\r', '\n'], "")
    } else {
        value.replace("\r\n", "\n").replace('\r', "\n")
    };
    cleaned
        .chars()
        .filter(|c| !c.is_control() || (!single_line && *c == '\n') || *c == '\t')
        .collect()
}

fn char_boundary(value: &str, byte: usize) -> usize {
    let mut byte = byte.min(value.len());
    while !value.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

fn reveal(offset: f32, at: f32, extent: f32, visible: f32) -> f32 {
    if at < offset || extent >= visible {
        at
    } else if at + extent > offset + visible {
        at + extent - visible
    } else {
        offset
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
            editor.view = Some(View {
                rect: Rect::new(0.0, 0.0, w, h),
                size: 16.0,
            });
            editor.prepare_view(&mut self.text, self.chain, true).unwrap();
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

        e.mouse_down(
            &mut f.text,
            f.chain,
            Vec2::new(mid_rect.x, mid_rect.y + mid_rect.height * 0.5),
            1,
            false,
        );
        assert_eq!(e.caret_byte(), 5);

        e.replace(",");
        assert_eq!(e.value, "hello, world");
        assert_eq!(e.caret_byte(), 6);
    }

    #[test]
    fn select_all_word_jump_delete_cut_and_undo_redo() {
        let mut f = Fixture::new();
        let mut e = Editor::single("alpha beta_gamma delta");
        f.view(&mut e, 400.0, 36.0);

        f.key(&mut e, "a", true, false);
        assert_eq!(e.selected(), "alpha beta_gamma delta");
        assert_eq!(e.value, "alpha beta_gamma delta");

        f.key(&mut e, "ArrowLeft", false, false);
        assert_eq!(e.caret_byte(), 0);
        f.key(&mut e, "ArrowRight", true, false);
        assert_eq!(e.caret_byte(), 5);
        f.key(&mut e, "ArrowRight", true, true);
        assert_eq!(e.selected(), " beta_gamma");
        assert_eq!(e.cut().as_deref(), Some(" beta_gamma"));
        assert_eq!(e.value, "alpha delta");

        assert!(f.key(&mut e, "z", true, false));
        assert_eq!(e.value, "alpha beta_gamma delta");
        assert!(f.key(&mut e, "y", true, false));
        assert_eq!(e.value, "alpha delta");

        f.key(&mut e, "End", false, false);
        assert!(f.key(&mut e, "Backspace", true, false));
        assert_eq!(e.value, "alpha ");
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
        single.state.caret.byte_index = 5;
        single.after_edit = true;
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
        assert!(e.scroll.x > 0.0, "end caret should scroll viewport right");

        f.key(&mut e, "Home", false, false);
        f.view(&mut e, 120.0, 36.0);
        assert_eq!(e.scroll.x, 0.0, "Home should scroll viewport back to start");
    }

    #[test]
    fn android_utf16_composing_autocorrect_replaces_without_doubling() {
        let mut e = Editor::composer("");
        assert!(e.apply_utf16_edit(Some((0..0, "Theres")), 6, 6, Some(0..6)));
        assert_eq!(e.value, "Theres");
        assert_eq!(e.utf16_state(), (6, 6, 6, Some(0..6)));

        assert!(e.apply_utf16_edit(Some((0..6, "There's ")), 8, 8, None));
        assert_eq!(e.value, "There's ");
        assert_eq!(e.utf16_state(), (8, 8, 8, None));

        assert!(e.apply_utf16_edit(Some((8..8, "😀")), 10, 10, None));
        assert_eq!(e.value, "There's 😀");
        assert_eq!(e.read_utf16(8..10).as_deref(), Some("😀"));
    }

    #[test]
    fn web_ime_mirror_autocorrect_is_idempotent_and_never_doubles() {
        let mut e = Editor::composer("");
        assert!(e.sync_from_web_ime("Theres", 6, 6, Some(0), Some(6)));
        assert_eq!(e.value, "Theres");
        assert_eq!(e.state.composing, Some(0..6));

        assert!(e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert!(!e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert_eq!(e.value, "There's ");
        assert_eq!(e.caret_byte(), 8);
        assert_eq!(e.state.composing, None);

        assert!(e.sync_from_web_ime("hi 😀 ok", 5, 5, None, None));
        assert_eq!(e.caret_byte(), "hi 😀".len());
    }
}
