//! Simple vector icons drawn with Scene primitives (no icon font is available).

use ferrum_gfx::{Color, Point, Rect, Scene};

pub mod ink;
pub mod side_bar;

/// Icons the workbench can draw. `Char` falls back to a Unicode symbol rendered with the
/// UI font (only use symbols verified to exist in the installed fonts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Files,
    Search,
    SourceControl,
    Extensions,
    Output,
    Terminal,
    /// The prompt chevron `>` alone (a terminal agent's mark, `crate::mark`).
    Prompt,
    Problems,
    Gear,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Close,
    ArrowUp,
    ArrowDown,
    /// Codicons `arrow-left` / `arrow-right` (the title bar's Back / Forward).
    ArrowLeft,
    ArrowRight,
    Dot,
    SplitRight,
    Ellipsis,
    /// Codicon `lock` (a worktree that is locked or in use).
    Lock,
    Branch,
    Bell,
    Error,
    Warning,
    Info,
    NewFile,
    NewFolder,
    Refresh,
    /// Codicon `history`: a clock face whose rim turns back into an arrow (Show Chats).
    History,
    Collapse,
    ReplaceOne,
    ReplaceAll,
    /// Code action lightbulb (drawn by `lsp::symbols`).
    Lightbulb,
    /// LSP symbol / completion kind glyph (`SymbolKind` number; drawn by `lsp::symbols`).
    Symbol(u8),
    /// The remote indicator (two offset chevrons, `><`).
    Remote,
    /// Agent Customizations (codicon `tools`-like: a wrench beside a spark).
    Customize,
    /// The agents' spark (the four-pointed star of the agent avatar, "✦"): the Agent
    /// Customizations activity-bar entry. A stroke outline; at 16 px and below the points
    /// are shorter and the stroke one device pixel, so it stays crisp.
    AgentSpark,
    /// `+` (codicon `add`).
    Add,
    /// Codicon `sync`: two arrows chasing each other round a circle. The value is the
    /// rotation step of the spinning variant (`sync~spin`; 0 = upright, 12 steps a turn).
    Sync(u8),
    /// Codicon `cloud-upload` (Publish Branch).
    CloudUpload,
    /// Explorer rows: a file page, a closed folder, an open folder.
    File,
    Folder,
    FolderOpen,
    /// Codicon `comment-discussion`: two overlapping speech bubbles (the title bar's Chat).
    Chat,
    /// Codicons `layout-sidebar-left` / `-off`, `layout-panel` / `-off`,
    /// `layout-sidebar-right` / `-off`: a window outline with the part filled when it is
    /// shown (`true`) and only its divider drawn when it is hidden.
    LayoutSidebarLeft(bool),
    LayoutPanel(bool),
    LayoutSidebarRight(bool),
    /// A person (`status.collab.participants`; codicon `person`).
    Person,
    /// A person with a plus (the Share button and `status.collab`).
    LiveShare,
}

/// Draw `icon` centered in `r` with stroke color `c`. `s` is the nominal icon size (px).
pub fn draw(scene: &mut Scene, icon: Icon, r: Rect, c: Color) {
    let s = r.w.min(r.h);
    let cx = r.x + r.w * 0.5;
    let cy = r.y + r.h * 0.5;
    let p = |x: f32, y: f32| Point::new(cx + x * s, cy + y * s);
    let lw = (s / 14.0).clamp(1.0, 2.2);
    match icon {
        Icon::LiveShare => ink::live_share(scene, r, c),
        Icon::Person => {
            // Head and shoulders; the share form shifts left and adds a plus.
            let dx = 0.0;
            let hr = 0.15 * s;
            scene.border(Rect::new(cx + dx * s - hr, cy - 0.32 * s, hr * 2.0, hr * 2.0), lw, hr, c);
            scene.line(p(dx - 0.3, 0.36), p(dx - 0.26, 0.16), lw, c);
            scene.line(p(dx - 0.26, 0.16), p(dx - 0.12, 0.04), lw, c);
            scene.line(p(dx - 0.12, 0.04), p(dx + 0.12, 0.04), lw, c);
            scene.line(p(dx + 0.12, 0.04), p(dx + 0.26, 0.16), lw, c);
            scene.line(p(dx + 0.26, 0.16), p(dx + 0.3, 0.36), lw, c);
        }
        Icon::Files => {
            // Back page + front page with folded corner.
            scene.border(
                Rect::new(cx - 0.22 * s, cy - 0.38 * s, 0.5 * s, 0.62 * s),
                lw,
                1.5,
                c,
            );
            let front = Rect::new(cx - 0.36 * s, cy - 0.24 * s, 0.5 * s, 0.64 * s);
            scene.fill_rect(front.inset(lw), Color::TRANSPARENT);
            scene.border(front, lw, 1.5, c);
        }
        Icon::Search => {
            let rr = 0.22 * s;
            let ctr = p(-0.07, -0.07);
            scene.border(
                Rect::new(ctr.x - rr, ctr.y - rr, rr * 2.0, rr * 2.0),
                lw,
                rr,
                c,
            );
            scene.line(p(0.09, 0.09), p(0.34, 0.34), lw * 1.3, c);
        }
        Icon::SourceControl | Icon::Branch => {
            let rr = 0.09 * s;
            for (x, y) in [(-0.2, -0.3), (-0.2, 0.3), (0.2, -0.12)] {
                let q = p(x, y);
                scene.border(Rect::new(q.x - rr, q.y - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            }
            scene.line(p(-0.2, -0.2), p(-0.2, 0.2), lw, c);
            scene.line(p(0.2, -0.02), p(-0.15, 0.22), lw, c);
        }
        Icon::Extensions => {
            let q = 0.22 * s;
            for (x, y) in [(-0.3, -0.05), (-0.3, 0.2), (-0.05, 0.2)] {
                let o = p(x, y);
                scene.border(Rect::new(o.x - 0.0, o.y - 0.0, q, q), lw, 1.0, c);
            }
            let o = p(0.02, -0.36);
            scene.border(Rect::new(o.x, o.y, q, q), lw, 1.0, c);
        }
        Icon::Output | Icon::Terminal => {
            scene.border(
                Rect::new(cx - 0.38 * s, cy - 0.3 * s, 0.76 * s, 0.6 * s),
                lw,
                2.0,
                c,
            );
            scene.line(p(-0.22, -0.1), p(-0.08, 0.02), lw, c);
            scene.line(p(-0.08, 0.02), p(-0.22, 0.14), lw, c);
            scene.line(p(0.0, 0.15), p(0.2, 0.15), lw, c);
        }
        Icon::Prompt => {
            scene.line(p(-0.26, -0.4), p(0.22, 0.0), lw, c);
            scene.line(p(0.22, 0.0), p(-0.26, 0.4), lw, c);
        }
        Icon::Problems | Icon::Error => {
            let rr = 0.36 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(-0.13, -0.13), p(0.13, 0.13), lw, c);
            scene.line(p(0.13, -0.13), p(-0.13, 0.13), lw, c);
        }
        Icon::Customize => ink::customize(scene, r, c),
        Icon::AgentSpark => ink::agent_spark(scene, r, c),
        Icon::Add => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
        }
        Icon::Remote => ink::remote(scene, r, c),
        Icon::Warning => {
            scene.line(p(0.0, -0.36), p(-0.38, 0.3), lw, c);
            scene.line(p(0.0, -0.36), p(0.38, 0.3), lw, c);
            scene.line(p(-0.38, 0.3), p(0.38, 0.3), lw, c);
            scene.line(p(0.0, -0.12), p(0.0, 0.08), lw, c);
            scene.fill_rect(Rect::new(cx - lw * 0.5, cy + 0.15 * s, lw, lw), c);
        }
        Icon::Info => {
            let rr = 0.36 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(0.0, -0.04), p(0.0, 0.2), lw, c);
            scene.fill_rect(Rect::new(cx - lw * 0.5, cy - 0.18 * s, lw, lw), c);
        }
        Icon::Bell => {
            scene.border(
                Rect::new(cx - 0.22 * s, cy - 0.32 * s, 0.44 * s, 0.52 * s),
                lw,
                0.2 * s,
                c,
            );
            scene.line(p(-0.34, 0.2), p(0.34, 0.2), lw, c);
            scene.line(p(-0.06, 0.32), p(0.06, 0.32), lw, c);
        }
        Icon::Gear => {
            let rr = 0.17 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                let (sn, cs) = a.sin_cos();
                scene.line(p(cs * 0.24, sn * 0.24), p(cs * 0.36, sn * 0.36), lw * 1.4, c);
            }
        }
        Icon::ChevronRight => {
            scene.line(p(-0.1, -0.22), p(0.12, 0.0), lw, c);
            scene.line(p(0.12, 0.0), p(-0.1, 0.22), lw, c);
        }
        Icon::ChevronDown => {
            scene.line(p(-0.22, -0.1), p(0.0, 0.12), lw, c);
            scene.line(p(0.0, 0.12), p(0.22, -0.1), lw, c);
        }
        Icon::ChevronUp => {
            scene.line(p(-0.22, 0.1), p(0.0, -0.12), lw, c);
            scene.line(p(0.0, -0.12), p(0.22, 0.1), lw, c);
        }
        Icon::Close => {
            scene.line(p(-0.22, -0.22), p(0.22, 0.22), lw, c);
            scene.line(p(0.22, -0.22), p(-0.22, 0.22), lw, c);
        }
        Icon::ArrowUp => {
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
            scene.line(p(-0.22, -0.08), p(0.0, -0.3), lw, c);
            scene.line(p(0.22, -0.08), p(0.0, -0.3), lw, c);
        }
        Icon::ArrowDown => {
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
            scene.line(p(-0.22, 0.08), p(0.0, 0.3), lw, c);
            scene.line(p(0.22, 0.08), p(0.0, 0.3), lw, c);
        }
        Icon::ArrowLeft => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(-0.08, -0.22), p(-0.3, 0.0), lw, c);
            scene.line(p(-0.08, 0.22), p(-0.3, 0.0), lw, c);
        }
        Icon::ArrowRight => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(0.08, -0.22), p(0.3, 0.0), lw, c);
            scene.line(p(0.08, 0.22), p(0.3, 0.0), lw, c);
        }
        Icon::Dot => {
            let rr = 0.2 * s;
            scene.fill_rounded(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), rr, c);
        }
        Icon::SplitRight => {
            scene.border(
                Rect::new(cx - 0.36 * s, cy - 0.3 * s, 0.72 * s, 0.6 * s),
                lw,
                1.5,
                c,
            );
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
        }
        Icon::Lock => {
            // The body, and the shackle above it.
            scene.border(Rect::new(cx - 0.3 * s, cy - 0.04 * s, 0.6 * s, 0.4 * s), lw, 1.5, c);
            scene.border(Rect::new(cx - 0.18 * s, cy - 0.38 * s, 0.36 * s, 0.34 * s), lw, 0.18 * s, c);
        }
        Icon::Ellipsis => {
            let rr = 0.06 * s;
            for x in [-0.25, 0.0, 0.25] {
                let q = p(x, 0.0);
                scene.fill_rounded(Rect::new(q.x - rr, q.y - rr, rr * 2.0, rr * 2.0), rr, c);
            }
        }
        Icon::File => {
            let pg = Rect::new(cx - 0.3 * s, cy - 0.42 * s, 0.6 * s, 0.84 * s);
            scene.border(pg, lw, 1.5, c);
            for dy in [-0.12, 0.04, 0.2] {
                scene.line(p(-0.16, dy), p(0.16, dy), lw, c);
            }
        }
        Icon::Folder | Icon::FolderOpen => {
            let body = Rect::new(cx - 0.42 * s, cy - 0.24 * s, 0.84 * s, 0.6 * s);
            scene.border(body, lw, 1.5, c);
            // the tab on the upper left
            scene.line(p(-0.42, -0.24), p(-0.42, -0.34), lw, c);
            scene.line(p(-0.42, -0.34), p(-0.14, -0.34), lw, c);
            scene.line(p(-0.14, -0.34), p(-0.06, -0.24), lw, c);
            if icon == Icon::FolderOpen {
                scene.line(p(-0.3, 0.06), p(0.42, 0.06), lw, c);
            }
        }
        Icon::NewFile => ink::new_file(scene, r, c),
        Icon::NewFolder => ink::new_folder(scene, r, c),
        Icon::Refresh => ink::refresh(scene, r, c),
        Icon::History => {
            let rr = 0.32 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            // the rim opens at the upper left and ends in an arrow head (turning back)
            scene.fill_rect(Rect::new(cx - 0.4 * s, cy - 0.3 * s, 0.2 * s, 0.16 * s), Color::TRANSPARENT);
            scene.line(p(-0.36, -0.3), p(-0.32, -0.1), lw, c);
            scene.line(p(-0.32, -0.1), p(-0.14, -0.16), lw, c);
            // the hands: twelve o'clock to the centre, the centre to four o'clock
            scene.line(p(0.0, -0.2), p(0.0, 0.0), lw, c);
            scene.line(p(0.0, 0.0), p(0.14, 0.1), lw, c);
        }
        Icon::Collapse => ink::collapse_all(scene, r, c),
        Icon::ReplaceOne => ink::replace(scene, r, c, false),
        Icon::ReplaceAll => ink::replace(scene, r, c, true),
        Icon::Sync(step) => ink::sync(scene, r, c, step as f32 * std::f32::consts::TAU / 12.0),
        Icon::CloudUpload => {
            // Cloud outline: a flat base and three bumps, with an up arrow through it.
            let base_y = cy + 0.18 * s;
            scene.line(p(-0.36, 0.18), p(-0.12, 0.18), lw, c);
            scene.line(p(0.12, 0.18), p(0.36, 0.18), lw, c);
            for (x, y, rad) in [(-0.24, 0.04, 0.14), (0.0, -0.08, 0.2), (0.24, 0.04, 0.14)] {
                let o = p(x, y);
                let rr = rad * s;
                let n = 7;
                for i in 0..n {
                    let a0 = std::f32::consts::PI * (1.0 + i as f32 / n as f32);
                    let a1 = std::f32::consts::PI * (1.0 + (i + 1) as f32 / n as f32);
                    let q0 = Point::new(o.x + a0.cos() * rr, (o.y + a0.sin() * rr).min(base_y));
                    let q1 = Point::new(o.x + a1.cos() * rr, (o.y + a1.sin() * rr).min(base_y));
                    scene.line(q0, q1, lw, c);
                }
            }
            scene.line(p(0.0, 0.4), p(0.0, 0.0), lw, c);
            scene.line(p(-0.12, 0.12), p(0.0, 0.0), lw, c);
            scene.line(p(0.12, 0.12), p(0.0, 0.0), lw, c);
        }
        Icon::Chat => {
            // back bubble (upper right), outline only where the front one does not cover it
            scene.line(p(-0.08, -0.36), p(0.4, -0.36), lw, c);
            scene.line(p(0.4, -0.36), p(0.4, 0.06), lw, c);
            scene.line(p(0.4, 0.06), p(0.28, 0.06), lw, c);
            scene.line(p(0.28, 0.06), p(0.28, 0.2), lw, c);
            scene.line(p(-0.08, -0.36), p(-0.08, -0.2), lw, c);
            // front bubble (lower left) with its tail
            let front = Rect::new(cx - 0.42 * s, cy - 0.2 * s, 0.6 * s, 0.4 * s);
            scene.border(front, lw, 1.5, c);
            scene.line(p(-0.3, 0.2), p(-0.3, 0.38), lw, c);
            scene.line(p(-0.3, 0.38), p(-0.12, 0.2), lw, c);
        }
        Icon::LayoutSidebarLeft(on) => ink::layout(scene, r, c, ink::LayoutPart::Left, on),
        Icon::LayoutSidebarRight(on) => ink::layout(scene, r, c, ink::LayoutPart::Right, on),
        Icon::LayoutPanel(on) => ink::layout(scene, r, c, ink::LayoutPart::Panel, on),
        Icon::Lightbulb => crate::lsp::symbols::draw_lightbulb(scene, r, c),
        Icon::Symbol(k) => crate::lsp::symbols::draw_symbol(scene, k, r, c),
    }
}

/// Debug builds only: every `Icon` and `Glyph` (and the loose shapes) in a grid, each at
/// the box a button gives it (a 22 px slot, 20 % inset) and in the standard 16 px box, with
/// its name; the script step `icon-sheet <png>` renders it (never in a release build).
#[cfg(debug_assertions)]
pub fn paint_sheet(scene: &mut Scene, cx: &mut ferrum_gfx::Cx, th: &crate::theme::UiTheme, size: ferrum_gfx::Size) {
    use crate::view_kit::{Glyph, draw_glyph};
    type Draw = Box<dyn Fn(&mut Scene, Rect, Color)>;
    let ic = |i: Icon| -> Draw { Box::new(move |s: &mut Scene, r: Rect, c: Color| draw(s, i, r, c)) };
    let gl = |g: Glyph| -> Draw { Box::new(move |s: &mut Scene, r: Rect, c: Color| draw_glyph(s, g, r, c)) };
    let mut items: Vec<(String, Draw)> = Vec::new();
    for (n, i) in [
        ("Files", Icon::Files), ("Search", Icon::Search), ("SourceControl", Icon::SourceControl), ("Extensions", Icon::Extensions), ("Output", Icon::Output),
        ("Terminal", Icon::Terminal), ("Problems", Icon::Problems), ("Gear", Icon::Gear), ("ChevronRight", Icon::ChevronRight), ("ChevronDown", Icon::ChevronDown),
        ("ChevronUp", Icon::ChevronUp), ("Close", Icon::Close), ("ArrowUp", Icon::ArrowUp), ("ArrowDown", Icon::ArrowDown), ("ArrowLeft", Icon::ArrowLeft),
        ("ArrowRight", Icon::ArrowRight), ("Dot", Icon::Dot), ("SplitRight", Icon::SplitRight), ("Ellipsis", Icon::Ellipsis), ("Lock", Icon::Lock),
        ("Branch", Icon::Branch), ("Bell", Icon::Bell), ("Error", Icon::Error), ("Warning", Icon::Warning), ("Info", Icon::Info),
        ("NewFile", Icon::NewFile), ("NewFolder", Icon::NewFolder), ("Refresh", Icon::Refresh), ("History", Icon::History), ("Collapse", Icon::Collapse),
        ("ReplaceOne", Icon::ReplaceOne), ("ReplaceAll", Icon::ReplaceAll), ("Lightbulb", Icon::Lightbulb), ("Remote", Icon::Remote), ("Customize", Icon::Customize),
        ("AgentSpark", Icon::AgentSpark), ("Add", Icon::Add), ("Sync(0)", Icon::Sync(0)), ("Sync(3)", Icon::Sync(3)), ("CloudUpload", Icon::CloudUpload),
        ("File", Icon::File), ("Folder", Icon::Folder), ("FolderOpen", Icon::FolderOpen), ("Chat", Icon::Chat),
        ("LayoutSidebarLeft(on)", Icon::LayoutSidebarLeft(true)), ("LayoutSidebarLeft(off)", Icon::LayoutSidebarLeft(false)),
        ("LayoutPanel(on)", Icon::LayoutPanel(true)), ("LayoutPanel(off)", Icon::LayoutPanel(false)),
        ("LayoutSidebarRight(on)", Icon::LayoutSidebarRight(true)), ("LayoutSidebarRight(off)", Icon::LayoutSidebarRight(false)),
        ("Person", Icon::Person), ("LiveShare", Icon::LiveShare),
    ] {
        items.push((format!("Icon::{n}"), ic(i)));
    }
    for (n, g) in [("Plus", Glyph::Plus), ("Minus", Glyph::Minus), ("Discard", Glyph::Discard), ("OpenFile", Glyph::OpenFile), ("Copy", Glyph::Copy), ("Check", Glyph::Check), ("ClearAll", Glyph::ClearAll)] {
        items.push((format!("Glyph::{n}"), gl(g)));
    }
    items.push(("trash (terminal)".into(), Box::new(ink::trash)));
    items.push(("play (Customize Test)".into(), Box::new(ink::play)));
    items.push(("dots (Customize More)".into(), Box::new(ink::dots)));
    items.push(("send now (queue)".into(), Box::new(ink::send_now)));
    items.push(("pencil (queue Edit)".into(), Box::new(crate::agent::follow::draw_pencil)));
    scene.fill_rect(Rect::new(0.0, 0.0, size.w, size.h), th.editor_bg);
    let (cw, ch, cols) = (236.0f32, 34.0f32, 4usize);
    for (i, (name, d)) in items.iter().enumerate() {
        let (col, row) = (i % cols, i / cols);
        let (x, y) = (8.0 + col as f32 * cw, 8.0 + row as f32 * ch);
        // the button slot (22 px, hover shade on every other one), the icon at the button's inset
        let slot = Rect::new(x, y + 2.0, 22.0, 22.0);
        scene.fill_rounded(slot, 6.0, th.list_hover_bg.lerp(th.fg, 0.12));
        d(scene, slot.inset(slot.w * 0.2), th.icon_fg);
        // the same in the standard 16 px box, without the shade
        let big = Rect::new(x + 30.0, y + 5.0, 16.0, 16.0);
        d(scene, big, th.icon_fg);
        let l = cx.text().shape(name, ferrum_gfx::FontId::UI, 11.0, th.fg);
        scene.draw_text_line(&l, Point::new(x + 54.0, y + 4.0), 18.0);
    }
}

#[cfg(test)]
mod redraw_tests {
    use super::*;
    use ferrum_gfx::Size;

    fn shape(f: impl Fn(&mut Scene, Rect, Color), scale: f32) -> String {
        let mut sc = Scene::new(Size::new(64.0, 64.0), scale);
        f(&mut sc, Rect::new(8.0, 8.0, 16.0, 16.0), Color::WHITE);
        format!("{:?}", sc.inspect())
    }

    /// Icon redraw: pairs that must not be mistaken for each other differ in what is painted,
    /// at every scale.
    #[test]
    fn icons_that_must_differ_are_painted_differently() {
        for scale in [1.0, 1.5, 2.0] {
            let d = |i: Icon| shape(move |s, r, c| draw(s, i, r, c), scale);
            assert_ne!(d(Icon::ReplaceOne), d(Icon::ReplaceAll), "scale {scale}");
            for (on, off) in [
                (Icon::LayoutSidebarLeft(true), Icon::LayoutSidebarLeft(false)),
                (Icon::LayoutPanel(true), Icon::LayoutPanel(false)),
                (Icon::LayoutSidebarRight(true), Icon::LayoutSidebarRight(false)),
            ] {
                assert_ne!(d(on), d(off), "{on:?} scale {scale}");
            }
            // the queue's Send Now is not the plain up arrow of the composer's Send
            assert_ne!(shape(ink::send_now, scale), d(Icon::ArrowUp), "scale {scale}");
        }
    }
}
