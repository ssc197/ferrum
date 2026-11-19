//! Find / replace widget (per editor view): incremental search, match count,
//! case / whole word / regex toggles, replace one / all.

use crate::docs::{Document, LARGE_FILE_BYTES};
use crate::icons::{self, Icon};
use crate::theme::UiTheme;
use crate::workbench::Metrics;
use ferrum_gfx::ui::{HitMap, TextInput, TextInputStyle};
use ferrum_gfx::{Cx, FontId, Point, Rect, RectStyle, Scene};
use ferrum_text::{Finder, SearchOptions, SelectionSet};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindFocus {
    None,
    Find,
    Replace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindHit {
    ToggleReplace,
    Case,
    Word,
    Regex,
    Prev,
    Next,
    Close,
    ReplaceOne,
    ReplaceAll,
    FindInput,
    ReplaceInput,
    Body,
}

/// Matches are capped to keep huge documents responsive.
const MAX_MATCHES: usize = 20_000;

pub struct FindWidget {
    pub visible: bool,
    pub replace_visible: bool,
    pub input: TextInput,
    pub replace: TextInput,
    pub focus: FindFocus,
    pub opts: SearchOptions,
    pub matches: Vec<Range<usize>>,
    pub current: Option<usize>,
    key: Option<(u64, String, SearchOptions)>,
    pub error: bool,
    /// Matches were capped (or only searched near the caret in a huge file).
    pub limited: bool,
    pub rect: Rect,
    hits: HitMap<FindHit>,
    pub hover: Option<FindHit>,
}

impl Default for FindWidget {
    fn default() -> Self {
        Self::new()
    }
}

impl FindWidget {
    pub fn new() -> FindWidget {
        FindWidget {
            visible: false,
            replace_visible: false,
            input: TextInput::new().with_placeholder("Find"),
            replace: TextInput::new().with_placeholder("Replace"),
            focus: FindFocus::None,
            opts: SearchOptions::default(),
            matches: Vec::new(),
            current: None,
            key: None,
            error: false,
            limited: false,
            rect: Rect::ZERO,
            hits: HitMap::new(),
            hover: None,
        }
    }

    pub fn query(&self) -> &str {
        self.input.text()
    }

    pub fn finder(&self) -> Option<Finder> {
        if self.query().is_empty() {
            return None;
        }
        Finder::new(self.query(), self.opts).ok()
    }

    pub fn set_focus(&mut self, f: FindFocus) {
        self.focus = f;
        self.input.set_focused(f == FindFocus::Find);
        self.replace.set_focused(f == FindFocus::Replace);
    }

    pub fn invalidate(&mut self) {
        self.key = None;
    }

    /// Recompute matches if the query, options or document changed. Returns true when
    /// the match list changed.
    pub fn refresh(&mut self, doc: &Document, caret: usize) -> bool {
        if !self.visible {
            return false;
        }
        let key = (doc.buffer.version(), self.query().to_string(), self.opts);
        if self.key.as_ref() == Some(&key) {
            return false;
        }
        self.key = Some(key);
        self.matches.clear();
        self.error = false;
        self.limited = false;
        if self.query().is_empty() {
            self.current = None;
            return true;
        }
        match Finder::new(self.query(), self.opts) {
            Ok(f) => {
                let buf = &doc.buffer;
                let range = if buf.len_bytes() > LARGE_FILE_BYTES {
                    self.limited = true;
                    let s = buf.clip_offset(caret.saturating_sub(2 << 20));
                    let e = buf.clip_offset((caret + (2 << 20)).min(buf.len_bytes()));
                    s..e
                } else {
                    0..buf.len_bytes()
                };
                let mut all = f.find_in_range(buf, range);
                if all.len() > MAX_MATCHES {
                    all.truncate(MAX_MATCHES);
                    self.limited = true;
                }
                self.matches = all;
            }
            Err(_) => self.error = true,
        }
        true
    }

    /// Set `current` to the match equal to the primary selection, else the first
    /// match at/after it.
    pub fn sync_current(&mut self, sels: &SelectionSet) {
        let p = sels.primary();
        if self.matches.is_empty() {
            self.current = None;
            return;
        }
        if let Some(i) = self.matches.iter().position(|m| *m == p.range()) {
            self.current = Some(i);
            return;
        }
        let i = self.matches.partition_point(|m| m.start < p.start());
        self.current = Some(i % self.matches.len());
    }

    /// Index of the match to select for "next" from `from` (wrapping).
    pub fn next_index(&self, from: usize, forward: bool) -> Option<usize> {
        if self.matches.is_empty() {
            return None;
        }
        let n = self.matches.len();
        Some(if forward {
            let i = self.matches.partition_point(|m| m.start < from);
            i % n
        } else {
            let i = self.matches.partition_point(|m| m.start < from);
            (i + n - 1) % n
        })
    }

    pub fn count_label(&self) -> String {
        if self.query().is_empty() {
            return "No results".into();
        }
        if self.error {
            return "Invalid".into();
        }
        if self.matches.is_empty() {
            return "No results".into();
        }
        let total = if self.limited {
            format!("{}+", self.matches.len())
        } else {
            self.matches.len().to_string()
        };
        match self.current {
            Some(i) => format!("{} of {}", i + 1, total),
            None => format!("? of {total}"),
        }
    }

    pub fn hit(&self, p: Point) -> Option<FindHit> {
        if !self.visible || !self.rect.contains(p) {
            return None;
        }
        self.hits.hit(p).or(Some(FindHit::Body))
    }

    fn style(theme: &UiTheme, m: &Metrics) -> TextInputStyle {
        TextInputStyle {
            font: FontId::UI,
            font_size: m.ui,
            text: theme.input_fg,
            placeholder: theme.input_placeholder,
            background: theme.input_bg,
            border: theme.input_border,
            focus_border: theme.focus_border,
            selection: theme.selection,
            caret: theme.input_fg,
            radius: 2.0,
            padding: m.px(6.0),
        }
    }

    /// Paint at the top right of `area` (the editor's text + gutter rect).
    pub fn paint(&mut self, scene: &mut Scene, cx: &mut Cx, area: Rect, theme: &UiTheme, m: &Metrics) {
        self.hits.clear();
        if !self.visible {
            self.rect = Rect::ZERO;
            return;
        }
        let row_h = m.px(33.0);
        let w = m.px(430.0).min(area.w - m.px(20.0)).max(m.px(200.0));
        let h = if self.replace_visible { row_h * 2.0 - m.px(4.0) } else { row_h };
        let r = Rect::new(area.right() - w - m.px(28.0), area.y, w, h);
        self.rect = r;
        scene.shadow(r.translate(Point::new(0.0, 2.0)), m.px(8.0), theme.shadow);
        scene.rect(
            r,
            RectStyle {
                fill: theme.widget_bg,
                border_color: theme.widget_border,
                border_width: 1.0,
                radius: 4.0,
            },
        );
        let style = Self::style(theme, m);
        self.input.style = style;
        self.replace.style = style;
        let pad = m.px(4.0);
        let btn = m.px(22.0);
        let toggle_w = m.px(16.0);
        // Expand/collapse replace.
        let tr = Rect::new(r.x + 2.0, r.y + 2.0, toggle_w, h - 4.0);
        self.hits.push(tr, FindHit::ToggleReplace);
        if self.hover == Some(FindHit::ToggleReplace) {
            scene.fill_rounded(tr, 3.0, theme.status_hover_bg);
        }
        icons::draw(
            scene,
            if self.replace_visible {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            Rect::new(tr.x, r.y + (row_h - btn) * 0.5, tr.w, btn),
            theme.icon_fg,
        );
        let x0 = tr.right() + pad;
        let label = self.count_label();
        let label_line = cx.text().shape(
            &label,
            FontId::UI,
            m.ui_small + 1.0,
            if self.matches.is_empty() && !self.query().is_empty() {
                theme.error_fg
            } else {
                theme.widget_fg
            },
        );
        let count_w = m.px(72.0);
        let buttons_w = btn * 3.0 + pad * 2.0;
        let input_w = (r.right() - x0 - count_w - buttons_w - pad).max(m.px(80.0));
        let ih = m.px(24.0);
        let iy = r.y + (row_h - ih) * 0.5;
        let input_rect = Rect::new(x0, iy, input_w, ih);
        // Leave room for the three option toggles inside the input.
        let opt = m.px(20.0);
        scene.rect(
            input_rect,
            RectStyle {
                fill: theme.input_bg,
                border_color: theme.input_border,
                border_width: 1.0,
                radius: 2.0,
            },
        );
        let mut inner = style;
        inner.border = theme.input_bg;
        inner.focus_border = theme.input_bg;
        self.input.style = inner;
        let text_rect = Rect::new(x0 + 1.0, iy + 1.0, input_w - opt * 3.0 - 6.0, ih - 2.0);
        self.input.paint(scene, cx, text_rect);
        self.hits.push(input_rect, FindHit::FindInput);
        let opts = [
            (FindHit::Case, "Aa", self.opts.case_sensitive),
            (FindHit::Word, "ab", self.opts.whole_word),
            (FindHit::Regex, ".*", self.opts.regex),
        ];
        let mut ox = input_rect.right() - 3.0 - opt * 3.0;
        for (hit, txt, on) in opts {
            let b = Rect::new(ox, iy + (ih - opt) * 0.5, opt - 1.0, opt);
            if on {
                scene.rect(
                    b,
                    RectStyle {
                        fill: theme.input_option_active_bg,
                        border_color: theme.input_option_active_border,
                        border_width: 1.0,
                        radius: 3.0,
                    },
                );
            } else if self.hover == Some(hit) {
                scene.fill_rounded(b, 3.0, theme.status_hover_bg);
            }
            let l = cx.text().shape(txt, FontId::UI, m.ui_small + 1.0, theme.widget_fg);
            scene.draw_text_line(&l, Point::new(b.x + (b.w - l.width()) * 0.5, b.y), b.h);
            self.hits.push(b, hit);
            ox += opt;
        }
        if self.input.is_focused() {
            scene.border(input_rect, 1.0, 2.0, theme.focus_border);
        }
        let lx = input_rect.right() + pad + 2.0;
        scene.push_clip(Rect::new(lx, r.y, count_w, row_h));
        scene.draw_text_line(&label_line, Point::new(lx, r.y), row_h);
        scene.pop_clip();
        let mut bx = lx + count_w;
        for (hit, icon) in [
            (FindHit::Prev, Icon::ArrowUp),
            (FindHit::Next, Icon::ArrowDown),
            (FindHit::Close, Icon::Close),
        ] {
            let b = Rect::new(bx, r.y + (row_h - btn) * 0.5, btn, btn);
            if self.hover == Some(hit) {
                scene.fill_rounded(b, 3.0, theme.status_hover_bg);
            }
            let disabled = matches!(hit, FindHit::Prev | FindHit::Next) && self.matches.is_empty();
            let c = if disabled { theme.icon_fg.fade(0.4) } else { theme.icon_fg };
            icons::draw(scene, icon, b.inset(m.px(4.0)), c);
            self.hits.push(b, hit);
            bx += btn;
        }
        if self.replace_visible {
            let ry = r.y + row_h - m.px(4.0);
            let rr = Rect::new(x0, ry + (row_h - ih) * 0.5 - 2.0, input_w, ih);
            self.replace.paint(scene, cx, rr);
            self.hits.push(rr, FindHit::ReplaceInput);
            let mut bx = rr.right() + pad;
            for (hit, icon) in [
                (FindHit::ReplaceOne, Icon::ReplaceOne),
                (FindHit::ReplaceAll, Icon::ReplaceAll),
            ] {
                let b = Rect::new(bx, rr.y + (ih - btn) * 0.5, btn, btn);
                if self.hover == Some(hit) {
                    scene.fill_rounded(b, 3.0, theme.status_hover_bg);
                }
                icons::draw(scene, icon, b.inset(m.px(4.0)), theme.icon_fg);
                self.hits.push(b, hit);
                bx += btn + 2.0;
            }
        }
    }
}
