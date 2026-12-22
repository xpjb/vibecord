//! Shared single-line and multiline text editor backed by Sanscale layout geometry.
//! Sanscale owns visual caret placement, selection spans, and hit-testing; this widget
//! owns text state, selection, undo/redo, IME composition, and viewport scrolling.

use crate::render::{Layer, Renderer, color, intersect};
use sanscale::{
    Align, Caret, Draw, FontChainHandle, Layout, Motion, Rect, ShapedHandle, Style, TextService,
    Vec2, WordBoundaries,
};
use std::{borrow::Cow, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

const MAX_TEXT_BYTES: usize = 32 * 1024;
const MAX_UNDO: usize = 64;

#[derive(Clone)]
struct Snapshot {
    value: String,
    caret: Caret,
    anchor: usize,
}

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

struct SelectedWord(Range<usize>);

impl WordBoundaries for SelectedWord {
    fn prev_word(&self, _: usize) -> Option<usize> {
        Some(self.0.start)
    }
    fn next_word(&self, _: usize) -> Option<usize> {
        Some(self.0.end)
    }
}

struct CachedLayout {
    style: Style,
    block: ShapedHandle,
}

pub struct Editor {
    pub value: String,
    pub single_line: bool,
    center_one_line: bool,
    caret: Caret,
    anchor: usize,
    goal: Option<f32>,
    mouse_selection: Option<(Range<usize>, SelectionUnit)>,
    after_edit: bool,
    composition: Option<Composition>,
    native_composition: Option<Range<usize>>,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    layout: Option<CachedLayout>,
    view: Option<View>,
    scroll: Vec2,
    follow_caret: bool,
}

impl Editor {
    pub fn multi(value: impl Into<String>) -> Self {
        let value = normalize(&value.into(), false);
        let end = value.len();
        Self {
            value,
            single_line: false,
            center_one_line: false,
            caret: Caret {
                byte_index: end,
                line_index: 0,
            },
            anchor: end,
            goal: None,
            mouse_selection: None,
            after_edit: true,
            composition: None,
            native_composition: None,
            undo: Vec::new(),
            redo: Vec::new(),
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
        self.caret = Caret {
            byte_index: end,
            line_index: 0,
        };
        self.anchor = end;
        self.goal = None;
        self.mouse_selection = None;
        self.after_edit = true;
        self.composition = None;
        self.native_composition = None;
        self.undo.clear();
        self.redo.clear();
        self.layout = None;
        self.scroll = Vec2::new(0.0, 0.0);
        self.follow_caret = true;
    }

    pub fn range(&self) -> Range<usize> {
        self.caret.byte_index.min(self.anchor)..self.caret.byte_index.max(self.anchor)
    }

    pub fn selected(&self) -> &str {
        &self.value[self.range()]
    }

    pub fn caret_byte(&self) -> usize {
        self.caret.byte_index
    }

    pub fn anchor_byte(&self) -> usize {
        self.anchor
    }

    pub fn select_all(&mut self) {
        self.mouse_selection = None;
        self.native_composition = None;
        self.anchor = 0;
        self.caret.byte_index = self.value.len();
        self.after_edit = true;
        self.goal = None;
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
        self.native_composition = None;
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
        self.goal = None;
        self.follow_caret = true;
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            value: self.value.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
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
            self.undo.push(self.snapshot());
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
            self.redo.clear();
            self.value.replace_range(range.clone(), &value);
        }
        let inserted_end = range.start + value.len();
        self.caret.byte_index = self
            .value
            .grapheme_indices(true)
            .map(|(at, _)| at)
            .find(|&at| at >= inserted_end)
            .unwrap_or(self.value.len());
        self.anchor = self.caret.byte_index;
        self.composition = None;
        self.native_composition = None;
        self.layout = None;
        self.after_edit = true;
        self.goal = None;
        self.follow_caret = true;
        changed
    }

    pub fn utf16_offsets(&self) -> (usize, usize) {
        (
            byte_to_utf16(&self.value, self.anchor),
            byte_to_utf16(&self.value, self.caret.byte_index),
        )
    }

    pub fn utf16_state(&self) -> (usize, usize, usize, Option<Range<usize>>) {
        let len = self.value.encode_utf16().count();
        let anchor = byte_to_utf16(&self.value, self.anchor);
        let focus = byte_to_utf16(&self.value, self.caret.byte_index);
        let comp = self.native_composition.as_ref().and_then(|r| {
            let s = byte_to_utf16(&self.value, r.start);
            let e = byte_to_utf16(&self.value, r.end);
            (s < e).then_some(s..e)
        });
        (len, anchor, focus, comp)
    }

    pub fn read_utf16(&self, range: Range<usize>) -> Option<String> {
        let start = utf16_to_byte(&self.value, range.start)?;
        let end = utf16_to_byte(&self.value, range.end)?;
        (start <= end).then(|| self.value[start..end].to_owned())
    }

    pub fn apply_utf16_edit(
        &mut self,
        replace: Option<(Range<usize>, &str)>,
        anchor_u16: usize,
        focus_u16: usize,
        composition_u16: Option<Range<usize>>,
    ) -> bool {
        self.mouse_selection = None;
        if let Some((range_u16, text)) = replace {
            let Some(start) = utf16_to_byte(&self.value, range_u16.start) else {
                return false;
            };
            let Some(end) = utf16_to_byte(&self.value, range_u16.end) else {
                return false;
            };
            if start > end {
                return false;
            }
            let clean = normalize(text, self.single_line);
            if self.value.len() - (end - start) + clean.len() > MAX_TEXT_BYTES {
                return false;
            }
            if self.value[start..end] != clean {
                self.undo.push(self.snapshot());
                if self.undo.len() > MAX_UNDO {
                    self.undo.remove(0);
                }
                self.redo.clear();
                self.value.replace_range(start..end, &clean);
            }
        }
        let next_anchor = utf16_to_byte(&self.value, anchor_u16)
            .unwrap_or_else(|| char_boundary(&self.value, self.value.len()));
        let next_focus = utf16_to_byte(&self.value, focus_u16)
            .unwrap_or_else(|| char_boundary(&self.value, self.value.len()));
        self.anchor = next_anchor;
        self.caret.byte_index = next_focus;
        self.composition = None;
        self.native_composition = composition_u16.and_then(|r| {
            let s = utf16_to_byte(&self.value, r.start)?;
            let e = utf16_to_byte(&self.value, r.end)?;
            (s < e).then_some(s..e)
        });
        self.layout = None;
        self.after_edit = true;
        self.goal = None;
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
        let changed = self.value != clean;
        if changed {
            if comp_start_u16.is_none() {
                self.undo.push(self.snapshot());
                if self.undo.len() > MAX_UNDO {
                    self.undo.remove(0);
                }
                self.redo.clear();
            }
            self.value = clean;
        }
        self.anchor = utf16_to_byte(&self.value, anchor_u16).unwrap_or(self.value.len());
        self.caret.byte_index = utf16_to_byte(&self.value, focus_u16).unwrap_or(self.value.len());
        self.composition = None;
        self.native_composition = comp_start_u16.zip(comp_end_u16).and_then(|(s, e)| {
            let sb = utf16_to_byte(&self.value, s)?;
            let eb = utf16_to_byte(&self.value, e)?;
            (sb < eb).then_some(sb..eb)
        });
        self.layout = None;
        self.after_edit = true;
        self.goal = None;
        self.follow_caret = true;
        changed
    }

    pub fn undo(&mut self, redo: bool) -> bool {
        let previous = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        let Some(previous) = previous else {
            return false;
        };
        let current = self.snapshot();
        if redo {
            self.undo.push(current);
        } else {
            self.redo.push(current);
        }
        self.value = previous.value;
        self.caret = previous.caret;
        self.anchor = previous.anchor;
        self.composition = None;
        self.native_composition = None;
        self.layout = None;
        self.after_edit = false;
        self.goal = None;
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
            None => (Cow::Borrowed(&self.value), self.caret.byte_index),
        }
    }

    fn placed(&self, layout: &Layout) -> Caret {
        if self.composition.is_some() {
            let (_, byte) = self.display();
            layout.caret_after_edit(byte)
        } else if self.after_edit {
            layout.caret_after_edit(self.caret.byte_index)
        } else {
            layout.clamp_caret(self.caret)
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
            self.caret.line_index = self.placed(text.measure(block)).line_index;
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
        self.caret = Caret {
            byte_index: char_boundary(&self.value, caret.byte_index),
            ..caret
        };
        if !extend {
            self.anchor = self.caret.byte_index;
        }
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
        self.native_composition = None;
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
            let byte = self.caret.byte_index;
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

        if !deleting && !shift && !selection.is_empty() && matches!(key, "ArrowLeft" | "ArrowRight")
        {
            let byte = if key == "ArrowLeft" {
                selection.start
            } else {
                selection.end
            };
            let caret = layout.caret_at(byte);
            self.goal = None;
            self.place(caret, false);
            return false;
        }

        let words = Words { text: &self.value };
        let next = layout.caret_move(caret, motion, &mut self.goal, &words);
        if deleting {
            let byte = char_boundary(&self.value, next.byte_index);
            self.replace_range(
                byte.min(self.caret.byte_index)..byte.max(self.caret.byte_index),
                "",
            )
        } else {
            self.place(next, shift);
            false
        }
    }

    fn key_without_view(&mut self, key: &str, ctrl: bool, shift: bool) -> bool {
        let byte = self.caret.byte_index;
        let words = Words { text: &self.value };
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
            self.caret.byte_index = target;
            if !shift {
                self.anchor = target;
            }
            self.after_edit = true;
            self.follow_caret = true;
            false
        }
    }

    pub fn hit(&mut self, text: &mut TextService, chain: FontChainHandle, point: Vec2, extend: bool) {
        self.mouse_selection = None;
        self.native_composition = None;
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
            self.goal = None;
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
        self.anchor = range.start;
        self.place(layout.caret_at(range.end), true);
        self.mouse_selection = Some((range, unit));
    }

    fn unit_range(&self, layout: &Layout, unit: SelectionUnit) -> Range<usize> {
        let byte = self.caret.byte_index;
        let range = match unit {
            SelectionUnit::Paragraph => layout.select_paragraph_at(byte),
            SelectionUnit::Word => {
                let word = self
                    .value
                    .split_word_bound_indices()
                    .find(|(at, word)| *at <= byte && byte < at + word.len())
                    .or_else(|| self.value.split_word_bound_indices().next_back())
                    .map_or(byte..byte, |(at, word)| at..at + word.len());
                layout.select_word_at(byte, &SelectedWord(word))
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
            self.anchor = origin.end;
            range.start
        } else {
            self.anchor = origin.start;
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
                .or_else(|| self.native_composition.clone());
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
        if self.range().is_empty() || self.composing() {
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
        let inner = view.inner();
        let range = self.range();
        [(true, range.start), (false, range.end)]
            .into_iter()
            .filter_map(|(is_start, byte)| {
                let c = layout.caret_rect(layout.caret_after_edit(byte));
                let caret = Rect::new(
                    origin.x + c.x_em * view.size,
                    origin.y + c.y_em * view.size,
                    1.5,
                    c.height_em * view.size,
                );
                if caret.x < inner.x - 1.0
                    || caret.x > inner.x + inner.width + 1.0
                    || caret.y + caret.height <= inner.y
                    || caret.y >= inner.y + inner.height
                {
                    return None;
                }
                let diameter = (view.size * 0.95).clamp(12.0, 22.0);
                let x = caret.x - if is_start { diameter } else { 0.0 };
                let y = caret.y + caret.height;
                Some((is_start, caret, Rect::new(x, y, diameter, diameter)))
            })
            .collect()
    }

    pub fn grab_selection_handle(&mut self, text: &TextService, point: Vec2) -> Option<Vec2> {
        let radius = self.view?.size * 2.0;
        let (is_start, caret, _knob) = self
            .selection_handles(text)
            .into_iter()
            .filter_map(|h| {
                let cx = h.2.x + h.2.width * 0.5;
                let cy = h.2.y + h.2.height * 0.5;
                let d2 = (cx - point.x).powi(2) + (cy - point.y).powi(2);
                (d2 <= radius * radius).then_some((h, d2))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))?
            .0;
        let range = self.range();
        self.native_composition = None;
        self.anchor = if is_start { range.end } else { range.start };
        self.caret.byte_index = if is_start { range.start } else { range.end };
        self.after_edit = true;
        self.follow_caret = false;
        self.goal = None;
        Some(Vec2::new(
            point.x - caret.x,
            point.y - caret.y - caret.height * 0.5,
        ))
    }
}

fn byte_to_utf16(value: &str, byte: usize) -> usize {
    value[..char_boundary(value, byte)].encode_utf16().count()
}

fn utf16_to_byte(value: &str, target: usize) -> Option<usize> {
    let mut units = 0usize;
    for (byte, ch) in value.char_indices() {
        if units == target {
            return Some(byte);
        }
        units += ch.len_utf16();
        if units > target {
            return None;
        }
    }
    (units == target).then_some(value.len())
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

struct Words<'a> {
    text: &'a str,
}

fn word_kind(grapheme: &str) -> u8 {
    if grapheme.chars().all(char::is_whitespace) {
        0
    } else if grapheme.chars().any(|c| c.is_alphanumeric() || c == '_') {
        1
    } else {
        2
    }
}

impl WordBoundaries for Words<'_> {
    fn prev_word(&self, byte: usize) -> Option<usize> {
        let mut result = byte;
        let mut kind = 0;
        for (at, g) in self.text[..byte].grapheme_indices(true).rev() {
            let next = word_kind(g);
            if kind != 0 && next != kind {
                break;
            }
            result = at;
            kind = next;
        }
        Some(result)
    }

    fn next_word(&self, byte: usize) -> Option<usize> {
        let mut result = byte;
        let mut kind = 0;
        for (at, g) in self.text[byte..].grapheme_indices(true) {
            let next = word_kind(g);
            if kind != 0 && next != kind {
                break;
            }
            result = byte + at + g.len();
            kind = next;
        }
        Some(result)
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

        // Clicking back at the visual mid caret lands on the exact same byte index.
        e.mouse_down(
            &mut f.text,
            f.chain,
            Vec2::new(mid_rect.x, mid_rect.y + mid_rect.height * 0.5),
            1,
            false,
        );
        assert_eq!(e.caret_byte(), 5);

        // Inserting at mid inserts into the middle, not the end.
        e.replace(",");
        assert_eq!(e.value, "hello, world");
        assert_eq!(e.caret_byte(), 6);
    }

    #[test]
    fn select_all_word_jump_delete_cut_and_undo_redo() {
        let mut f = Fixture::new();
        let mut e = Editor::single("alpha beta_gamma delta");
        f.view(&mut e, 400.0, 36.0);

        // Ctrl+A selects all instead of clearing.
        f.key(&mut e, "a", true, false);
        assert_eq!(e.selected(), "alpha beta_gamma delta");
        assert_eq!(e.value, "alpha beta_gamma delta");

        // Collapse to start, jump word right, select next word, cut it.
        f.key(&mut e, "ArrowLeft", false, false);
        assert_eq!(e.caret_byte(), 0);
        f.key(&mut e, "ArrowRight", true, false);
        assert_eq!(e.caret_byte(), 5);
        f.key(&mut e, "ArrowRight", true, true);
        assert_eq!(e.selected(), " beta_gamma");
        assert_eq!(e.cut().as_deref(), Some(" beta_gamma"));
        assert_eq!(e.value, "alpha delta");

        // Undo restores the cut text; redo removes it again.
        assert!(f.key(&mut e, "z", true, false));
        assert_eq!(e.value, "alpha beta_gamma delta");
        assert!(f.key(&mut e, "y", true, false));
        assert_eq!(e.value, "alpha delta");

        // Ctrl+Backspace deletes whole word.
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

        // Double click selects a word; triple click selects the paragraph line.
        let mut single = Editor::single("one two three");
        f.view(&mut single, 400.0, 36.0);
        single.caret.byte_index = 5;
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
        // Gboard composes "Theres" with composing span 0..6.
        assert!(e.apply_utf16_edit(Some((0..0, "Theres")), 6, 6, Some(0..6)));
        assert_eq!(e.value, "Theres");
        assert_eq!(e.utf16_state(), (6, 6, 6, Some(0..6)));

        // Gboard autocorrects composing span 0..6 to "There's " and clears composition.
        assert!(e.apply_utf16_edit(Some((0..6, "There's ")), 8, 8, None));
        assert_eq!(e.value, "There's ");
        assert_eq!(e.utf16_state(), (8, 8, 8, None));

        // Emoji surrogate pair (2 UTF-16 code units, 4 UTF-8 bytes) round-trips cleanly.
        assert!(e.apply_utf16_edit(Some((8..8, "😀")), 10, 10, None));
        assert_eq!(e.value, "There's 😀");
        assert_eq!(e.read_utf16(8..10).as_deref(), Some("😀"));
    }

    #[test]
    fn web_ime_mirror_autocorrect_is_idempotent_and_never_doubles() {
        let mut e = Editor::composer("");
        // Composing "Theres"
        assert!(e.sync_from_web_ime("Theres", 6, 6, Some(0), Some(6)));
        assert_eq!(e.value, "Theres");
        assert_eq!(e.native_composition, Some(0..6));

        // Browser fires compositionend with autocorrected text, then fires input with same text.
        assert!(e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert!(!e.sync_from_web_ime("There's ", 8, 8, None, None));
        assert_eq!(e.value, "There's ");
        assert_eq!(e.caret_byte(), 8);
        assert_eq!(e.native_composition, None);

        // Surrogate pair offsets map to exact UTF-8 byte boundary.
        assert!(e.sync_from_web_ime("hi 😀 ok", 5, 5, None, None));
        assert_eq!(e.caret_byte(), "hi 😀".len());
    }
}
