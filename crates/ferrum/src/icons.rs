//! Simple vector icons drawn with Scene primitives (no icon font is available).

use ferrum_gfx::{Color, Point, Rect, Scene};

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
    /// A person with a plus.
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
        Icon::Person | Icon::LiveShare => {
            // Head and shoulders; the share form shifts left and adds a plus.
            let dx = if icon == Icon::LiveShare { -0.12 } else { 0.0 };
            let hr = 0.15 * s;
            scene.border(Rect::new(cx + dx * s - hr, cy - 0.32 * s, hr * 2.0, hr * 2.0), lw, hr, c);
            scene.line(p(dx - 0.3, 0.36), p(dx - 0.26, 0.16), lw, c);
            scene.line(p(dx - 0.26, 0.16), p(dx - 0.12, 0.04), lw, c);
            scene.line(p(dx - 0.12, 0.04), p(dx + 0.12, 0.04), lw, c);
            scene.line(p(dx + 0.12, 0.04), p(dx + 0.26, 0.16), lw, c);
            scene.line(p(dx + 0.26, 0.16), p(dx + 0.3, 0.36), lw, c);
            if icon == Icon::LiveShare {
                scene.line(p(0.34, -0.24), p(0.34, 0.04), lw, c);
                scene.line(p(0.2, -0.1), p(0.48, -0.1), lw, c);
            }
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
        Icon::Customize => {
            // a wrench: a ring at the upper right, its handle down-left
            let rr = 0.13 * s;
            let o = p(0.17, -0.17);
            scene.border(Rect::new(o.x - rr, o.y - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            scene.line(p(0.08, -0.08), p(-0.3, 0.3), lw * 1.6, c);
            // a spark at the lower right (agents)
            scene.line(p(0.24, 0.12), p(0.24, 0.4), lw, c);
            scene.line(p(0.1, 0.26), p(0.38, 0.26), lw, c);
            // a spark at the upper left
            scene.line(p(-0.3, -0.38), p(-0.3, -0.16), lw, c);
            scene.line(p(-0.41, -0.27), p(-0.19, -0.27), lw, c);
        }
        Icon::AgentSpark => {
            // four points on the axes joined through a waist near the centre (concave sides)
            let (out, waist) = if s <= 16.5 { (0.40, 0.11) } else { (0.44, 0.10) };
            let pts = [p(0.0, -out), p(waist, -waist), p(out, 0.0), p(waist, waist), p(0.0, out), p(-waist, waist), p(-out, 0.0), p(-waist, -waist)];
            let w = if s <= 16.5 { lw.max(1.0) } else { lw * 1.1 };
            for i in 0..pts.len() {
                scene.line(pts[i], pts[(i + 1) % pts.len()], w, c);
            }
            // a small spark at the upper right (more than one agent, the "customize" note)
            let q = |x: f32, y: f32| p(x, y);
            scene.line(q(0.30, -0.42), q(0.30, -0.24), w * 0.85, c);
            scene.line(q(0.21, -0.33), q(0.39, -0.33), w * 0.85, c);
        }
        Icon::Add => {
            scene.line(p(-0.3, 0.0), p(0.3, 0.0), lw, c);
            scene.line(p(0.0, -0.3), p(0.0, 0.3), lw, c);
        }
        Icon::Remote => {
            // `>` upper left, `<` lower right, like VS Code's remote indicator.
            scene.line(p(-0.36, -0.36), p(-0.12, -0.14), lw, c);
            scene.line(p(-0.12, -0.14), p(-0.36, 0.08), lw, c);
            scene.line(p(0.36, -0.08), p(0.12, 0.14), lw, c);
            scene.line(p(0.12, 0.14), p(0.36, 0.36), lw, c);
        }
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
        Icon::NewFile | Icon::NewFolder => {
            if icon == Icon::NewFile {
                scene.border(
                    Rect::new(cx - 0.3 * s, cy - 0.36 * s, 0.46 * s, 0.66 * s),
                    lw,
                    1.0,
                    c,
                );
            } else {
                scene.border(
                    Rect::new(cx - 0.38 * s, cy - 0.22 * s, 0.62 * s, 0.48 * s),
                    lw,
                    1.0,
                    c,
                );
                scene.line(p(-0.38, -0.22), p(-0.2, -0.32), lw, c);
            }
            scene.line(p(0.28, 0.06), p(0.28, 0.38), lw, c);
            scene.line(p(0.12, 0.22), p(0.44, 0.22), lw, c);
        }
        Icon::Refresh => {
            let rr = 0.28 * s;
            scene.border(Rect::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), lw, rr, c);
            // Gap + arrow head on the top right.
            scene.fill_rect(
                Rect::new(cx + 0.02 * s, cy - 0.34 * s, 0.3 * s, 0.2 * s),
                Color::TRANSPARENT,
            );
            scene.line(p(0.12, -0.36), p(0.28, -0.28), lw, c);
            scene.line(p(0.28, -0.28), p(0.2, -0.12), lw, c);
        }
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
        Icon::Collapse => {
            scene.border(
                Rect::new(cx - 0.3 * s, cy - 0.3 * s, 0.6 * s, 0.6 * s),
                lw,
                1.0,
                c,
            );
            scene.line(p(-0.15, 0.0), p(0.15, 0.0), lw, c);
        }
        Icon::ReplaceOne | Icon::ReplaceAll => {
            scene.border(
                Rect::new(cx - 0.36 * s, cy - 0.3 * s, 0.3 * s, 0.26 * s),
                lw,
                1.0,
                c,
            );
            scene.line(p(0.06, -0.17), p(0.36, -0.17), lw, c);
            scene.line(p(0.26, -0.26), p(0.36, -0.17), lw, c);
            scene.border(
                Rect::new(cx + 0.06 * s, cy + 0.06 * s, 0.3 * s, 0.26 * s),
                lw,
                1.0,
                c,
            );
            if icon == Icon::ReplaceAll {
                scene.border(
                    Rect::new(cx - 0.36 * s, cy + 0.06 * s, 0.3 * s, 0.26 * s),
                    lw,
                    1.0,
                    c,
                );
            }
        }
        Icon::Sync(step) => {
            let rot = step as f32 * std::f32::consts::TAU / 12.0;
            let rr = 0.3 * s;
            // A point on the circle at `a` radians (0 = right, clockwise on screen), rotated.
            let at = |a: f32, rad: f32| Point::new(cx + (a + rot).cos() * rad, cy + (a + rot).sin() * rad);
            use std::f32::consts::PI;
            for half in [0.0, PI] {
                // An arc of ~140 degrees, then an arrow head at its end.
                let (a0, a1) = (half + 0.25 * PI, half + 0.95 * PI);
                let n = 8;
                for i in 0..n {
                    let t0 = a0 + (a1 - a0) * i as f32 / n as f32;
                    let t1 = a0 + (a1 - a0) * (i + 1) as f32 / n as f32;
                    scene.line(at(t0, rr), at(t1, rr), lw, c);
                }
                let tip = at(a1, rr);
                let head = 0.16 * s;
                scene.line(tip, at(a1 - 0.32, rr + head * 0.7), lw, c);
                scene.line(tip, at(a1 - 0.32, rr - head * 0.7), lw, c);
            }
        }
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
        Icon::LayoutSidebarLeft(on) | Icon::LayoutPanel(on) | Icon::LayoutSidebarRight(on) => {
            let outer = Rect::new((cx - 0.4 * s).round(), (cy - 0.34 * s).round(), (0.8 * s).round(), (0.68 * s).round());
            scene.border(outer, lw, 1.0, c);
            let part = match icon {
                Icon::LayoutSidebarLeft(_) => Rect::new(outer.x, outer.y, (outer.w * 0.36).round(), outer.h),
                Icon::LayoutSidebarRight(_) => {
                    let w = (outer.w * 0.36).round();
                    Rect::new(outer.right() - w, outer.y, w, outer.h)
                }
                _ => {
                    let h = (outer.h * 0.42).round();
                    Rect::new(outer.x, outer.bottom() - h, outer.w, h)
                }
            };
            if on {
                scene.fill_rect(part, c);
            } else {
                match icon {
                    Icon::LayoutSidebarLeft(_) => scene.fill_rect(Rect::new(part.right() - lw, part.y, lw, part.h), c),
                    Icon::LayoutSidebarRight(_) => scene.fill_rect(Rect::new(part.x, part.y, lw, part.h), c),
                    _ => scene.fill_rect(Rect::new(part.x, part.y, part.w, lw), c),
                }
            }
        }
        Icon::Lightbulb => crate::lsp::symbols::draw_lightbulb(scene, r, c),
        Icon::Symbol(k) => crate::lsp::symbols::draw_symbol(scene, k, r, c),
    }
}
