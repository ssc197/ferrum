//! Scripted headless mode: runs the full workbench offscreen (same code path as the
//! window), feeds synthetic input from a script, pumps background services, writes
//! screenshots and state dumps.
//!
//! Script steps (one per line, `#` comments):
//! `key ctrl+shift+p` (space-separated keys = sequence), `type hello`, `click x y`,
//! `rclick x y`, `mclick x y`, `dblclick x y`, `tripleclick x y`, `drag x1 y1 x2 y2`,
//! `move x y`, `scroll x y dy`, `cmd <id> [json args]`, `wait <ms>`, `hold <ms>`, `wait-quiet <q> <t>`, `settle`,
//! `shot <path.png>`, `icon-sheet <path.png>` (debug builds: every icon in a grid), `dump-painted <path.json>`, `assert-text <substr>`, `assert-no-text <substr>`,
//! `assert-state <json-pointer> <json value>`, `dump-state <path.json>`,
//! `resize w h`, `write-file <path> <text with \n escapes>`, `blur`, `focus`.
//! `win-key <chord> [text]`: one key press as Windows reports it, the chord's modifiers plus
//! the text the layout produced (`win-key ctrl+alt+q @` is AltGr+Q on a German layout),
//! through the window's own translation (`ferrum_gfx::key_press_text`, AltGr rule on).
//! Terminal: `wait-term <timeout_ms> <text>` (until the terminal screen contains text),
//! `assert-term-text <text>`, `assert-no-term-text <text>`,
//! `wait-state [timeout_ms] <json-pointer> <json value>`,
//! `wait-for <ms> <json-pointer> <op> <json>` (poll the dumped state until it holds),
//! `wait-delta <ms> <json-pointer> <n>` (until a counter has grown by `n` since the step began),
//! `ctrlclick x y`, `ctrlmove x y`, `drop <paths>`, `advance <ms>` (move the virtual clock: dialogs ignore
//! all input for `modal::INPUT_GUARD` after they appear, measured on that clock),
//! `fire-timer <id>` (fire that workbench timer now, as a due one fires; fails when it is not armed),
//! `dialog pick <path>... | pick-noconfirm <path>... | cancel | unavailable` (answer the fake
//! system file dialog: scripted runs never open a real one).
//! `chat-term-send <text>` (debug builds only): text to the newest terminal chat's program, as a paste.
//! `mark-sheet [theme]` (debug builds only): the screen becomes the agent mark sheet
//! (`mark::sheet`) in that theme (a built-in name, `High Contrast`, or the window's).

use crate::workbench::{Focus, Hit, StartOptions, TIMER_AUTOSCROLL, Workbench};
use anyhow::{Context as _, Result, bail};
use ferrum_gfx::{Cx, Event, Headless, Key, Keystroke, Modifiers, MouseButton, Point, Rect, Scene, Size, TextConfig};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A rect as dump-state writes it: `[x, y, w, h]`.
pub fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

/// `/docs/<i>/syntax`: the language, how many highlight spans the current tree gives for the first
/// 64 KiB (0 with no tree, no grammar, or a tree of an older text; `try_lock`, never waits), and
/// how many parses its worker completed.
fn doc_syntax_json(d: &crate::docs::Document) -> Value {
    let len = d.buffer.len_bytes().min(65536);
    let tokens = d.syntax.as_ref().and_then(|s| s.highlights(0..len, d.buffer.version())).map_or(0, |v| v.len());
    let fences = d.syntax.as_ref().map(|s| s.missed_fences().into_iter().map(|g| g.id()).collect::<Vec<_>>());
    json!({ "language": d.language.id, "tokens": tokens, "parses": d.syntax.as_ref().map(|s| s.generation()), "missedFences": fences })
}

pub struct ScriptOptions {
    pub screenshot: Option<PathBuf>,
    pub size: Size,
    pub scale: f32,
    pub script: Option<PathBuf>,
    pub render: bool,
}

struct Signal {
    flag: Mutex<bool>,
    cv: Condvar,
}

struct Runner {
    wb: Workbench,
    h: Headless,
    signal: Arc<Signal>,
    size: Size,
    scale: f32,
    render: bool,
    scene: Scene,
    /// `mark-sheet [theme]` ran: the screenshot is the mark sheet in that theme ("" = the
    /// window's), not the workbench (debug builds only).
    #[cfg(debug_assertions)]
    mark_sheet: Option<String>,
}

/// Text a key would insert (US layout), like winit's `KeyEvent::text`.
pub(crate) fn key_text(k: &Keystroke) -> Option<String> {
    if k.mods.ctrl || k.mods.alt || k.mods.meta {
        return None;
    }
    match k.key {
        Key::Space => Some(" ".into()),
        Key::Char(c) => {
            if !k.mods.shift {
                return Some(c.to_string());
            }
            let shifted = match c {
                'a'..='z' => c.to_ascii_uppercase(),
                '1' => '!',
                '2' => '@',
                '3' => '#',
                '4' => '$',
                '5' => '%',
                '6' => '^',
                '7' => '&',
                '8' => '*',
                '9' => '(',
                '0' => ')',
                '-' => '_',
                '=' => '+',
                '[' => '{',
                ']' => '}',
                '\\' => '|',
                ';' => ':',
                '\'' => '"',
                ',' => '<',
                '.' => '>',
                '/' => '?',
                '`' => '~',
                other => other,
            };
            Some(shifted.to_string())
        }
        _ => None,
    }
}

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t")
}

impl Runner {
    fn cx(&mut self) -> &mut Cx {
        self.h.cx()
    }

    fn event(&mut self, ev: Event) {
        let cx = self.h.cx();
        self.wb.handle_event(ev, cx);
        self.count_redraw();
        self.layout_pass();
    }

    /// A frame the windowed app would have painted: a redraw was requested since last look.
    fn count_redraw(&mut self) {
        if self.h.cx().take_redraw_request() {
            self.wb.redraws += 1;
        }
    }

    /// Paint without rendering so hit regions / line layouts are current.
    fn layout_pass(&mut self) {
        self.wb.size = self.size;
        self.scene.clear(self.size, self.scale);
        let cx = self.h.cx();
        #[cfg(debug_assertions)]
        if let Some(theme) = &self.mark_sheet {
            crate::mark::sheet(&mut self.scene, cx, &self.wb.theme, &self.wb.m, self.size, theme);
            return;
        }
        self.wb.paint(&mut self.scene, cx);
    }

    fn fire_timers(&mut self) {
        let due = self.wb.timers.take_due(Instant::now());
        for id in due {
            let cx = self.h.cx();
            self.wb.handle_event(Event::Timer(id), cx);
        }
    }

    /// Pump wakes and timers for `ms`.
    fn pump(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            self.fire_timers();
            self.count_redraw();
            let now = Instant::now();
            if now >= deadline || self.wb.signal_exit {
                break;
            }
            let until = self.wb.timers.next_deadline().map(|t| t.min(deadline)).unwrap_or(deadline);
            let timeout = until.saturating_duration_since(now).max(Duration::from_millis(1));
            let woke = {
                let g = self.signal.flag.lock().unwrap_or_else(|e| e.into_inner());
                let (mut g, _) = self
                    .signal
                    .cv
                    .wait_timeout_while(g, timeout, |f| !*f)
                    .unwrap_or_else(|e| e.into_inner());
                let w = *g;
                *g = false;
                w
            };
            if woke {
                let cx = self.h.cx();
                self.wb.on_wake(cx);
                self.count_redraw();
            }
        }
        // (The closing wake of a pump is bookkeeping for the script, not a window wake.)
        let wakes = self.wb.wakes;
        let cx = self.h.cx();
        self.wb.on_wake(cx);
        self.count_redraw();
        self.wb.wakes = wakes;
        self.layout_pass();
    }

    /// Pump until background work is done (or 10 s pass).
    fn settle(&mut self) {
        let start = Instant::now();
        loop {
            self.pump(30);
            if self.wb.is_idle() || start.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
        self.pump(30);
    }

    fn shot(&mut self, path: &str) -> Result<()> {
        if !self.render {
            log::info!("--no-render: skipping screenshot {path}");
            return Ok(());
        }
        let (size, scale) = (self.size, self.scale);
        self.wb.size = size;
        let wb = &mut self.wb;
        #[cfg(debug_assertions)]
        let img = match &self.mark_sheet {
            Some(theme) => {
                let (th, m) = (wb.theme.clone(), wb.m);
                self.h.render(size, scale, |scene, cx| crate::mark::sheet(scene, cx, &th, &m, size, theme))?
            }
            None => self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?,
        };
        #[cfg(not(debug_assertions))]
        let img = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
        if let Some(p) = std::path::Path::new(path).parent() {
            let _ = std::fs::create_dir_all(p);
        }
        img.save_png(path)?;
        println!("wrote {path} ({}x{})", img.width, img.height);
        Ok(())
    }

    /// Debug builds only: `icon-sheet <png>` renders every `Icon` and `Glyph` at the
    /// window's scale (see `icons::paint_sheet`).
    #[cfg(debug_assertions)]
    fn icon_sheet(&mut self, path: &str) -> Result<()> {
        if !self.render {
            log::info!("--no-render: skipping icon sheet {path}");
            return Ok(());
        }
        let (size, scale) = (self.size, self.scale);
        let th = self.wb.theme.clone();
        let img = self.h.render(size, scale, |scene, cx| crate::icons::paint_sheet(scene, cx, &th, size))?;
        img.save_png(path)?;
        println!("wrote {path} ({}x{})", img.width, img.height);
        Ok(())
    }

    /// The `[x, y, w, h]` rect at a JSON pointer of the current dump-state.
    fn rect_at(&mut self, ptr: &str) -> Result<Rect> {
        let ptr = ptr.trim();
        let state = self.dump();
        let v = state.pointer(ptr).with_context(|| format!("click-at: nothing at {ptr}"))?;
        let a: Vec<f32> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_f64()).map(|x| x as f32).collect()).unwrap_or_default();
        if a.len() != 4 {
            bail!("click-at: {ptr} is not an [x, y, w, h] rect: {v}");
        }
        Ok(Rect::new(a[0], a[1], a[2], a[3]))
    }

    fn click(&mut self, x: f32, y: f32, button: MouseButton, count: u32, mods: Modifiers) {
        let pos = Point::new(x, y);
        self.event(Event::MouseMove { pos, mods });
        self.event(Event::MouseDown { button, pos, click_count: count, mods });
        self.event(Event::MouseUp { button, pos, mods });
    }

    fn step(&mut self, line: &str) -> Result<()> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return Ok(());
        }
        let (op, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let nums = |n: usize| -> Result<Vec<f32>> {
            let v: Vec<f32> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
            if v.len() < n {
                bail!("`{op}` needs {n} numbers: {line}");
            }
            Ok(v)
        };
        match op {
            "key" => {
                for k in rest.split_whitespace() {
                    let ks = Keystroke::parse(k).map_err(|e| anyhow::anyhow!("{e}"))?;
                    let text = key_text(&ks);
                    self.event(Event::ModifiersChanged(ks.mods));
                    self.event(Event::KeyDown { key: ks.key, mods: ks.mods, text, repeat: false });
                    self.event(Event::KeyUp { key: ks.key, mods: ks.mods });
                    self.event(Event::ModifiersChanged(Modifiers::NONE));
                }
            }
            "key-repeat" => {
                // key-repeat <chord>...: each an auto-repeated press (a key held down: no release)
                for k in rest.split_whitespace() {
                    let ks = Keystroke::parse(k).map_err(|e| anyhow::anyhow!("{e}"))?;
                    let text = key_text(&ks);
                    self.event(Event::ModifiersChanged(ks.mods));
                    self.event(Event::KeyDown { key: ks.key, mods: ks.mods, text, repeat: true });
                    self.event(Event::ModifiersChanged(Modifiers::NONE));
                }
            }
            "type" => {
                let text = unescape(rest);
                for ch in text.chars() {
                    if ch == '\n' {
                        self.event(Event::KeyDown { key: Key::Enter, mods: Modifiers::NONE, text: None, repeat: false });
                        continue;
                    }
                    let key = if ch == ' ' { Key::Space } else { Key::Char(ch.to_ascii_lowercase()) };
                    let mods = if ch.is_ascii_uppercase() { Modifiers::SHIFT } else { Modifiers::NONE };
                    self.event(Event::KeyDown { key, mods, text: Some(ch.to_string()), repeat: false });
                }
            }
            "text" => self.event(Event::TextInput(unescape(rest))),
            "bench-type" => {
                // Typing latency: KeyDown delivery -> end of the paint showing it (+ GPU
                // render/readback when rendering is enabled).
                let n: usize = rest.parse().unwrap_or(100);
                let mut cpu = Vec::with_capacity(n);
                let mut full = Vec::with_capacity(n);
                // The UI thread's own CPU time per key (event + paint), next to wall time.
                let mut tcpu = Vec::with_capacity(n);
                for i in 0..n {
                    let ch = (b'a' + (i % 26) as u8) as char;
                    let t0 = Instant::now();
                    let c0 = ferrum_platform::process::thread_cpu_ns();
                    self.event(Event::KeyDown { key: Key::Char(ch), mods: Modifiers::NONE, text: Some(ch.to_string()), repeat: false });
                    cpu.push(t0.elapsed().as_secs_f64() * 1000.0);
                    if let (Some(a), Some(b)) = (c0, ferrum_platform::process::thread_cpu_ns()) {
                        tcpu.push(b.saturating_sub(a) as f64 / 1e6);
                    }
                    if self.render {
                        let (size, scale) = (self.size, self.scale);
                        let wb = &mut self.wb;
                        let _ = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                        full.push(t0.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                let stat = |v: &mut Vec<f64>| -> String {
                    if v.is_empty() {
                        return "n/a".into();
                    }
                    v.sort_by(|a, b| a.total_cmp(b));
                    let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
                    format!("median {:.3} ms, p95 {:.3} ms, max {:.3} ms", q(0.5), q(0.95), v[v.len() - 1])
                };
                println!("bench-type {n} keys: event+paint {}; thread CPU {}; with GPU render+readback {}", stat(&mut cpu), stat(&mut tcpu), stat(&mut full));
                {
                    let q = |f: f64| if cpu.is_empty() { 0.0 } else { cpu[((cpu.len() - 1) as f64 * f).round() as usize] };
                    let qc = |f: f64| if tcpu.is_empty() { 0.0 } else { tcpu[((tcpu.len() - 1) as f64 * f).round() as usize] };
                    self.wb.bench_type = Some(json!({"keys": n, "median_ms": q(0.5), "p95_ms": q(0.95), "max_ms": cpu.last().copied().unwrap_or(0.0), "cpu_median_ms": qc(0.5), "cpu_p95_ms": qc(0.95)}));
                }
            }
            "win-key" => {
                let (chord, raw) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let ks = Keystroke::parse(chord).map_err(|e| anyhow::anyhow!("{e}"))?;
                let raw = unescape(raw.trim());
                let (mods, text) = ferrum_gfx::key_press_text(ks.mods, Some(&raw), true);
                self.event(Event::ModifiersChanged(ks.mods));
                self.event(Event::KeyDown { key: ks.key, mods, text, repeat: false });
                self.event(Event::KeyUp { key: ks.key, mods });
                self.event(Event::ModifiersChanged(Modifiers::NONE));
            }
            "bench-key" => {
                // One key press (`bench-key ctrl+end`): its event + paint, wall and UI-thread
                // CPU; then `bench-frames N` measures the frames that follow it.
                let ks = Keystroke::parse(rest.trim()).map_err(|e| anyhow::anyhow!("{e}"))?;
                let text = key_text(&ks);
                let t0 = Instant::now();
                let c0 = ferrum_platform::process::thread_cpu_ns();
                self.event(Event::ModifiersChanged(ks.mods));
                self.event(Event::KeyDown { key: ks.key, mods: ks.mods, text, repeat: false });
                self.event(Event::KeyUp { key: ks.key, mods: ks.mods });
                self.event(Event::ModifiersChanged(Modifiers::NONE));
                let cpu = match (c0, ferrum_platform::process::thread_cpu_ns()) {
                    (Some(a), Some(b)) => format!("{:.3} ms", b.saturating_sub(a) as f64 / 1e6),
                    _ => "n/a".into(),
                };
                println!("bench-key {}: wall {:.3} ms; thread CPU {cpu}", rest.trim(), t0.elapsed().as_secs_f64() * 1000.0);
            }
            "bench-frames" => {
                // The next N frames as the window would paint them while redraws are asked
                // for (progressive work: wrapping a long line, ...): each frame's UI-thread CPU.
                let n: usize = rest.trim().parse().unwrap_or(30);
                let mut tcpu = Vec::with_capacity(n);
                let mut frames = 0;
                for _ in 0..n {
                    let c0 = ferrum_platform::process::thread_cpu_ns();
                    let cx = self.h.cx();
                    self.wb.on_wake(cx);
                    self.layout_pass();
                    if let (Some(a), Some(b)) = (c0, ferrum_platform::process::thread_cpu_ns()) {
                        tcpu.push(b.saturating_sub(a) as f64 / 1e6);
                    }
                    frames += 1;
                    if !self.h.cx().take_redraw_request() {
                        break;
                    }
                }
                tcpu.sort_by(|a, b| a.total_cmp(b));
                let max = tcpu.last().copied().unwrap_or(0.0);
                let med = tcpu.get(tcpu.len() / 2).copied().unwrap_or(0.0);
                println!("bench-frames {frames} frames: thread CPU median {med:.3} ms, max {max:.3} ms");
            }
            "bench-scroll" => {
                // Scrolling frame cost: `bench-scroll N x y dy` — N precise wheel events of dy
                // px at (x, y), each followed by a frame (scene build, and the software
                // render when rendering is on). Prints wall time and the UI thread's CPU time.
                let v: Vec<f32> = rest.split_whitespace().filter_map(|s| s.parse().ok()).collect();
                let n = v.first().copied().unwrap_or(100.0) as usize;
                let (x, y, dy) = (v.get(1).copied().unwrap_or(600.0), v.get(2).copied().unwrap_or(300.0), v.get(3).copied().unwrap_or(19.0));
                let (mut wall, mut tcpu) = (Vec::with_capacity(n), Vec::with_capacity(n));
                for _ in 0..n {
                    let t0 = Instant::now();
                    let c0 = ferrum_platform::process::thread_cpu_ns();
                    self.event(Event::Scroll { delta: ferrum_gfx::Point::new(0.0, dy), pos: Point::new(x, y), mods: Modifiers::NONE, precise: true });
                    if self.render {
                        let (size, scale) = (self.size, self.scale);
                        let wb = &mut self.wb;
                        let _ = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                    }
                    wall.push(t0.elapsed().as_secs_f64() * 1000.0);
                    if let (Some(a), Some(b)) = (c0, ferrum_platform::process::thread_cpu_ns()) {
                        tcpu.push(b.saturating_sub(a) as f64 / 1e6);
                    }
                }
                let stat = |v: &mut Vec<f64>| -> String {
                    if v.is_empty() {
                        return "n/a".into();
                    }
                    v.sort_by(|a, b| a.total_cmp(b));
                    let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
                    format!("median {:.3} ms, p95 {:.3} ms, max {:.3} ms", q(0.5), q(0.95), v[v.len() - 1])
                };
                println!("bench-scroll {n} frames: wall {}; thread CPU {}", stat(&mut wall), stat(&mut tcpu));
            }
            "bench-save" => {
                // Save latency: Ctrl+S delivery -> the active document is clean again (the
                // write on its worker, the journal's saved record, the completion on the UI
                // thread). One typed char before each save. `bench-save N`.
                let n: usize = rest.parse().unwrap_or(50);
                let mut lat = Vec::with_capacity(n);
                for i in 0..n {
                    let ch = (b'a' + (i % 26) as u8) as char;
                    self.event(Event::KeyDown { key: Key::Char(ch), mods: Modifiers::NONE, text: Some(ch.to_string()), repeat: false });
                    let ks = Keystroke::parse("ctrl+s").map_err(|e| anyhow::anyhow!("{e}"))?;
                    let t0 = Instant::now();
                    self.event(Event::KeyDown { key: ks.key, mods: ks.mods, text: None, repeat: false });
                    self.event(Event::KeyUp { key: ks.key, mods: ks.mods });
                    let dirty = |s: &Self| s.wb.active_doc_id().and_then(|d| s.wb.docs.get(d)).is_none_or(|d| d.is_dirty() || s.wb.docs.save_pending(d.id));
                    while dirty(self) && t0.elapsed() < Duration::from_secs(10) {
                        let g = self.signal.flag.lock().unwrap_or_else(|e| e.into_inner());
                        let (mut g, _) = self.signal.cv.wait_timeout_while(g, Duration::from_millis(50), |f| !*f).unwrap_or_else(|e| e.into_inner());
                        *g = false;
                        drop(g);
                        let cx = self.h.cx();
                        self.wb.on_wake(cx);
                    }
                    lat.push(t0.elapsed().as_secs_f64() * 1000.0);
                    self.pump(5);
                }
                lat.sort_by(|a, b| a.total_cmp(b));
                let q = |f: f64| if lat.is_empty() { 0.0 } else { lat[((lat.len() - 1) as f64 * f).round() as usize] };
                println!("bench-save {n} saves: ctrl+s to clean median {:.3} ms, p95 {:.3} ms, max {:.3} ms", q(0.5), q(0.95), lat.last().copied().unwrap_or(0.0));
            }
            "bench-type-busy" => {
                // Typing latency while background work streams in: before each key the
                // pending wake (agent messages, ...) is handled first, as the window's event
                // loop would; the key's latency includes that wake. `bench-type-busy N gap_ms`.
                // Per key, the UI thread's CPU per phase: the wake (agent model update), the
                // key event (editor edit), the paint (of it: the editor groups, the
                // Secondary Side Bar = chat, the chat's layout work) and, when rendering, the
                // software renderer (flatten + tile diff + raster) with the tiles it
                // repainted. Wall-clock numbers depend on the machine's load: printed; the
                // CPU numbers are what the key costs whatever else runs.
                let mut it = rest.split_whitespace();
                let n: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(100);
                let gap: u64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(16);
                let cpu_now = ferrum_platform::process::thread_cpu_ns;
                let ms = |a: Option<u64>, b: Option<u64>| b.zip(a).map(|(b, a)| b.saturating_sub(a) as f64 / 1e6).unwrap_or(0.0);
                let mut lat = Vec::with_capacity(n);
                let mut cpu = Vec::with_capacity(n);
                let mut wake_cpu = Vec::with_capacity(n);
                let mut ev_cpu = Vec::with_capacity(n);
                let mut paint_cpu = Vec::with_capacity(n);
                let mut editor_cpu = Vec::with_capacity(n);
                let mut aux_cpu = Vec::with_capacity(n);
                let mut layout_cpu = Vec::with_capacity(n);
                let mut render_cpu = Vec::with_capacity(n);
                let mut tiles = Vec::with_capacity(n);
                let mut layout_bytes = 0u64;
                let mut keys_with_layout = 0u64;
                let mut wakes = 0u64;
                let redraws0 = self.wb.redraws;
                self.wb.agent.wake_events_max = 0;
                let _ = crate::agent::perf::take_chat_layout();
                for i in 0..n {
                    std::thread::sleep(Duration::from_millis(gap));
                    let ch = (b'a' + (i % 26) as u8) as char;
                    let c0 = cpu_now();
                    let t0 = Instant::now();
                    let woke = {
                        let mut g = self.signal.flag.lock().unwrap_or_else(|e| e.into_inner());
                        std::mem::replace(&mut *g, false)
                    };
                    if woke {
                        wakes += 1;
                        let cx = self.h.cx();
                        self.wb.on_wake(cx);
                    }
                    let c1 = cpu_now();
                    {
                        let cx = self.h.cx();
                        self.wb.handle_event(Event::KeyDown { key: Key::Char(ch), mods: Modifiers::NONE, text: Some(ch.to_string()), repeat: false }, cx);
                    }
                    self.count_redraw();
                    let c2 = cpu_now();
                    if self.render {
                        let (size, scale) = (self.size, self.scale);
                        self.wb.size = size;
                        let wb = &mut self.wb;
                        let _ = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                    } else {
                        self.layout_pass();
                    }
                    let c3 = cpu_now();
                    lat.push(t0.elapsed().as_secs_f64() * 1000.0);
                    let pc = crate::agent::perf::PAINT_CPU.get();
                    let lay = crate::agent::perf::take_chat_layout();
                    cpu.push(ms(c0, c3));
                    wake_cpu.push(ms(c0, c1));
                    ev_cpu.push(ms(c1, c2));
                    paint_cpu.push(pc.total_ns as f64 / 1e6);
                    editor_cpu.push(pc.editor_ns as f64 / 1e6);
                    aux_cpu.push(pc.aux_ns as f64 / 1e6);
                    layout_cpu.push(lay.ns as f64 / 1e6);
                    layout_bytes += lay.bytes;
                    keys_with_layout += u64::from(lay.calls > 0);
                    if self.render {
                        render_cpu.push((ms(c2, c3) - pc.total_ns as f64 / 1e6).max(0.0));
                        tiles.push(self.h.software_stats().map(|s| s.tiles_repainted as f64).unwrap_or(0.0));
                    }
                }
                let q = |v: &mut Vec<f64>, f: f64| {
                    v.sort_by(|a, b| a.total_cmp(b));
                    if v.is_empty() { 0.0 } else { v[((v.len() - 1) as f64 * f).round() as usize] }
                };
                let frames = self.wb.redraws - redraws0;
                let out = json!({"keys": n, "wakes": wakes, "frames": frames,
                    "median_ms": q(&mut lat, 0.5), "p95_ms": q(&mut lat, 0.95), "max_ms": q(&mut lat, 1.0),
                    "cpu_median_ms": q(&mut cpu, 0.5), "cpu_p95_ms": q(&mut cpu, 0.95), "cpu_max_ms": q(&mut cpu, 1.0),
                    "wake_cpu_p95_ms": q(&mut wake_cpu, 0.95), "event_cpu_p95_ms": q(&mut ev_cpu, 0.95),
                    "paint_cpu_p95_ms": q(&mut paint_cpu, 0.95), "editor_cpu_p95_ms": q(&mut editor_cpu, 0.95), "chat_cpu_p95_ms": q(&mut aux_cpu, 0.95),
                    "chat_layout_cpu_p95_ms": q(&mut layout_cpu, 0.95), "chat_layout_cpu_max_ms": q(&mut layout_cpu, 1.0),
                    "chat_layout_bytes": layout_bytes, "keys_with_chat_layout": keys_with_layout,
                    "render_cpu_p95_ms": q(&mut render_cpu, 0.95), "tiles_p95": q(&mut tiles, 0.95), "tiles_max": q(&mut tiles, 1.0),
                    "max_events_per_wake": self.wb.agent.wake_events_max});
                println!("bench-type-busy {out}");
                self.wb.bench_type = Some(out);
            }
            "click" | "rclick" | "mclick" | "dblclick" | "tripleclick" | "altclick" | "shiftclick" | "ctrlclick" => {
                let v = nums(2)?;
                let (button, count, mods) = match op {
                    "rclick" => (MouseButton::Right, 1, Modifiers::NONE),
                    "mclick" => (MouseButton::Middle, 1, Modifiers::NONE),
                    "dblclick" => (MouseButton::Left, 2, Modifiers::NONE),
                    "tripleclick" => (MouseButton::Left, 3, Modifiers::NONE),
                    "altclick" => (MouseButton::Left, 1, Modifiers::ALT),
                    "shiftclick" => (MouseButton::Left, 1, Modifiers::SHIFT),
                    "ctrlclick" => (MouseButton::Left, 1, Modifiers::CTRL),
                    _ => (MouseButton::Left, 1, Modifiers::NONE),
                };
                if count > 1 {
                    // Deliver the preceding clicks of a multi-click too.
                    for c in 1..count {
                        self.click(v[0], v[1], button, c, mods);
                    }
                }
                self.click(v[0], v[1], button, count, mods);
            }
            "advance-lsp-clock" => {
                // advance-lsp-clock <secs>: move the language-server supervisors' simulated
                // clock (needs FERRUM_LSP_SIM_CLOCK=1). Not a command, so it is not itself a frame.
                let secs: f64 = rest.trim().parse().context("advance-lsp-clock <secs>")?;
                let clock = crate::lsp::SIM_CLOCK.get().context("advance-lsp-clock needs FERRUM_LSP_SIM_CLOCK=1")?;
                clock.advance(Duration::from_secs_f64(secs));
            }
            "click-toast" => {
                // click-toast <button label>: a real click on that button of a toast.
                let label = unescape(rest);
                let boxes = self.wb.toasts.layout(self.wb.toast_area(), &self.wb.m);
                let target = boxes.iter().find_map(|b| {
                    let t = self.wb.toasts.list.iter().find(|t| t.id == b.id)?;
                    b.buttons.iter().find(|(_, i)| t.actions.get(*i).is_some_and(|a| a.label == label)).map(|(r, _)| *r)
                });
                let r = target.with_context(|| format!("no toast button {label:?}"))?;
                self.click(r.x + r.w * 0.5, r.y + r.h * 0.5, MouseButton::Left, 1, Modifiers::NONE);
            }
            "click-at" => {
                // click-at <json-pointer>: a click at the centre of the [x, y, w, h] rect at
                // that pointer in the current dump-state.
                let r = self.rect_at(rest)?;
                self.click(r.x + r.w * 0.5, r.y + r.h * 0.5, MouseButton::Left, 1, Modifiers::NONE);
            }
            "rclick-at" => {
                // rclick-at <json-pointer>: the same with the right button.
                let r = self.rect_at(rest)?;
                self.click(r.x + r.w * 0.5, r.y + r.h * 0.5, MouseButton::Right, 1, Modifiers::NONE);
            }
            "move-to" => {
                // move-to <json-pointer>: the pointer to the centre of that rect.
                let r = self.rect_at(rest)?;
                self.event(Event::MouseMove { pos: Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5), mods: Modifiers::NONE });
            }
            "assert-pixel" => {
                // assert-pixel <x> <y> <#rrggbb>: the rendered colour at a logical point.
                let mut it = rest.split_whitespace();
                let (x, y, hex) = (it.next(), it.next(), it.next());
                let (Some(x), Some(y), Some(hex)) = (x.and_then(|v| v.parse::<f32>().ok()), y.and_then(|v| v.parse::<f32>().ok()), hex) else {
                    bail!("assert-pixel <x> <y> <#rrggbb>: {line}");
                };
                let want = u32::from_str_radix(hex.trim_start_matches('#'), 16).context("assert-pixel colour")?;
                let want = [(want >> 16) as u8, (want >> 8) as u8, want as u8];
                if !self.render {
                    bail!("assert-pixel needs --screenshot (rendering)");
                }
                let (size, scale) = (self.size, self.scale);
                let wb = &mut self.wb;
                let img = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                let px = img.pixel((x * scale) as u32, (y * scale) as u32);
                let diff = (0..3).map(|i| (px[i] as i32 - want[i] as i32).abs()).max().unwrap_or(0);
                if diff > 3 {
                    bail!("assert-pixel: ({x}, {y}) is #{:02X}{:02X}{:02X}, expected {hex}", px[0], px[1], px[2]);
                }
            }
            "hover-status" => {
                // hover-status <status item id>: move the mouse onto that status bar item.
                let r = self.wb.status.rect_of(rest.trim()).with_context(|| format!("no status item {rest:?}"))?;
                self.event(Event::MouseMove { pos: Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5), mods: Modifiers::NONE });
            }
            "click-status" => {
                // click-status <status item id>: a left click on the middle of that item.
                let r = self.wb.status.rect_of(rest.trim()).with_context(|| format!("no status item {rest:?}"))?;
                self.click(r.x + r.w * 0.5, r.y + r.h * 0.5, MouseButton::Left, 1, Modifiers::NONE);
            }
            "move" => {
                let v = nums(2)?;
                self.event(Event::MouseMove { pos: Point::new(v[0], v[1]), mods: Modifiers::NONE });
            }
            "tclick" | "tdblclick" | "ttripleclick" | "tctrlclick" | "tctrlmove" | "trclick" => {
                // Terminal-cell addressed mouse steps: `tclick <row> <col>` etc. (font independent).
                let v = nums(2)?;
                let p = crate::terminal::cell_center(&mut self.wb, v[0] as usize, v[1] as usize).context("no terminal cell there")?;
                match op {
                    "tctrlmove" => {
                        self.event(Event::ModifiersChanged(Modifiers::CTRL));
                        self.event(Event::MouseMove { pos: p, mods: Modifiers::CTRL });
                    }
                    "tdblclick" => {
                        self.click(p.x, p.y, MouseButton::Left, 1, Modifiers::NONE);
                        self.click(p.x, p.y, MouseButton::Left, 2, Modifiers::NONE);
                    }
                    "ttripleclick" => {
                        for c in 1..=3 {
                            self.click(p.x, p.y, MouseButton::Left, c, Modifiers::NONE);
                        }
                    }
                    "tctrlclick" => self.click(p.x, p.y, MouseButton::Left, 1, Modifiers::CTRL),
                    "trclick" => self.click(p.x, p.y, MouseButton::Right, 1, Modifiers::NONE),
                    _ => self.click(p.x, p.y, MouseButton::Left, 1, Modifiers::NONE),
                }
            }
            "mousedown" | "mouseup" | "mousemove" => {
                // Raw pointer steps for tests that need a button held across other events.
                let v = nums(2)?;
                let pos = Point::new(v[0], v[1]);
                let mods = Modifiers::NONE;
                match op {
                    "mousedown" => {
                        self.event(Event::MouseMove { pos, mods });
                        self.event(Event::MouseDown { button: MouseButton::Left, pos, click_count: 1, mods });
                    }
                    "mouseup" => self.event(Event::MouseUp { button: MouseButton::Left, pos, mods }),
                    _ => self.event(Event::MouseMove { pos, mods }),
                }
            }
            "mouseleave" => self.event(Event::MouseLeave),
            "ctrlmove" => {
                let v = nums(2)?;
                self.event(Event::ModifiersChanged(Modifiers::CTRL));
                self.event(Event::MouseMove { pos: Point::new(v[0], v[1]), mods: Modifiers::CTRL });
            }
            "drag" => {
                let v = nums(4)?;
                let (a, b) = (Point::new(v[0], v[1]), Point::new(v[2], v[3]));
                let mods = Modifiers::NONE;
                self.event(Event::MouseMove { pos: a, mods });
                self.event(Event::MouseDown { button: MouseButton::Left, pos: a, click_count: 1, mods });
                for i in 1..=8 {
                    let t = i as f32 / 8.0;
                    let p = Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                    self.event(Event::MouseMove { pos: p, mods });
                }
                self.event(Event::MouseUp { button: MouseButton::Left, pos: b, mods });
            }
            "scroll" => {
                let v = nums(3)?;
                self.event(Event::Scroll {
                    delta: Point::new(0.0, v[2]),
                    pos: Point::new(v[0], v[1]),
                    mods: Modifiers::NONE,
                    precise: true,
                });
            }
            "scroll-at" => {
                // scroll-at <json-pointer> <dy>: the wheel over the centre of that rect.
                let (ptr, dy) = rest.rsplit_once(char::is_whitespace).context("scroll-at <json-pointer> <dy>")?;
                let r = self.rect_at(ptr.trim())?;
                let dy: f32 = dy.trim().parse().context("scroll-at <json-pointer> <dy>")?;
                self.event(Event::Scroll { delta: Point::new(0.0, dy), pos: Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5), mods: Modifiers::NONE, precise: true });
            }
            "cmd" => {
                let (id, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let args: Value = if args.trim().is_empty() {
                    Value::Null
                } else {
                    serde_json::from_str(args.trim()).context("cmd args must be JSON")?
                };
                let cx = self.h.cx();
                // A scripted command stands for the user's own input event.
                self.wb.in_user_input = true;
                let ok = self.wb.run_command(cx, id, &args);
                self.wb.in_user_input = false;
                if !ok {
                    bail!("unknown command {id}");
                }
                self.layout_pass();
            }
            "try-cmd" => {
                // `try-cmd <id> [json]`: like `cmd`, but an unknown command is not an error (the
                // toast "command '<id>' not found" is what a test looks at).
                let (id, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let args: Value = if args.trim().is_empty() { Value::Null } else { serde_json::from_str(args.trim()).context("try-cmd args must be JSON")? };
                let cx = self.h.cx();
                self.wb.in_user_input = true;
                let _ = self.wb.run_command(cx, id, &args);
                self.wb.in_user_input = false;
                self.layout_pass();
            }
            "dump-commands" => {
                // dump-commands <path>: every command id with its feature ("core" or the
                // feature id), sorted, one per line (the pinned list of tests/commands.txt).
                let mut lines: Vec<String> = self.wb.commands.iter().map(|c| format!("{} {}", c.id, c.feature.map_or("core", |f| f.id()))).collect();
                lines.sort();
                lines.dedup();
                std::fs::write(rest.trim(), lines.join("\n") + "\n").with_context(|| format!("write {}", rest.trim()))?;
            }
            // clipboard-text <text>: text on the clipboard, `\n` a line break: the in-process one
            // when headless, the OS clipboard under FERRUM_SCRIPT_WINDOWED (as clipboard-image)
            "clipboard-text" => self.h.cx().clipboard_set(unescape(rest)),
            "clipboard-image" => {
                // clipboard-image <path> | none: the image on the (in-process) clipboard
                let img = if rest.trim() == "none" {
                    None
                } else {
                    let p = PathBuf::from(rest.trim());
                    let mime = crate::agent::attach::image_mime(&p).unwrap_or("application/octet-stream").to_string();
                    Some(ferrum_gfx::clipimage::ClipImage { mime, bytes: std::fs::read(&p).with_context(|| format!("read {}", p.display()))? })
                };
                ferrum_gfx::clipimage::set_local(img);
            }
            "drop" => {
                // drop <path>...: files / folders dropped on the window.
                let paths: Vec<PathBuf> = rest.split_whitespace().map(PathBuf::from).collect();
                self.event(Event::FilesDropped(paths));
            }
            "advance" => {
                // advance <ms>: move the workbench's virtual clock (the dialog input guard
                // runs on it; real time spent in `wait` / `settle` does not count).
                let ms: u64 = rest.parse().context("advance <ms>")?;
                self.wb.clock.advance(Duration::from_millis(ms));
            }
            "fire-timer" => {
                // fire-timer <id>: an armed one-shot timer fires now, exactly as a due one does
                // (taken off the list, then its event); one not armed is an error.
                let id: u64 = rest.trim().parse().context("fire-timer <id>")?;
                if !self.wb.timers.list.iter().any(|t| t.1 == id) {
                    bail!("fire-timer {id}: the timer is not armed");
                }
                self.wb.timers.list.retain(|t| t.1 != id);
                let cx = self.h.cx();
                self.wb.handle_event(Event::Timer(id), cx);
                self.count_redraw();
            }
            "wait" => {
                let ms: u64 = rest.parse().context("wait <ms>")?;
                self.pump(ms);
            }
            "settle" => self.settle(),
            // wait-quiet <quiet_ms> <timeout_ms>: pump until the window has had no wake, no
            // repaint and no armed timer for <quiet_ms> in a row (background work such as
            // detection and watchers settled); an error after <timeout_ms>
            "wait-quiet" => {
                let (q, t) = rest.split_once(' ').context("wait-quiet <quiet_ms> <timeout_ms>")?;
                let (q, t): (u64, u64) = (q.trim().parse().context("quiet_ms")?, t.trim().parse().context("timeout_ms")?);
                let end = Instant::now() + Duration::from_millis(t);
                let mut since = Instant::now();
                let mut seen = (self.wb.wakes, self.wb.redraws);
                loop {
                    self.pump(50);
                    let now = (self.wb.wakes, self.wb.redraws);
                    if now != seen || !self.wb.timers.list.is_empty() {
                        seen = now;
                        since = Instant::now();
                    } else if since.elapsed() >= Duration::from_millis(q) {
                        break;
                    }
                    if Instant::now() >= end {
                        bail!("wait-quiet: the window was not quiet for {q} ms within {t} ms");
                    }
                }
            }
            // hold <ms>: the runner sleeps without handling a wake (tests: what arrives meanwhile
            // is handled in one wake afterwards)
            "hold" => {
                let ms: u64 = rest.parse().context("hold <ms>")?;
                std::thread::sleep(Duration::from_millis(ms));
            }
            "wait-state" => {
                // wait-state [timeout_ms] <json-pointer> <json value>: pump until the state
                // matches. The timeout is optional (default 10 s); pointers start with '/'.
                let rest = rest.trim_start();
                let (ms, rest) = match rest.split_once(char::is_whitespace) {
                    Some((first, tail)) if !first.starts_with('/') => {
                        (first.parse::<u64>().context("wait-state [timeout_ms] <pointer> <json>")?, tail.trim_start())
                    }
                    _ => (10_000, rest),
                };
                let (ptr, val) = rest.split_once(char::is_whitespace).context("wait-state [timeout_ms] <pointer> <json>")?;
                let want: Value = serde_json::from_str(val.trim()).context("wait-state value must be JSON")?;
                let deadline = Instant::now() + Duration::from_millis(ms);
                loop {
                    let got = self.dump().pointer(ptr).cloned().unwrap_or(Value::Null);
                    if got == want {
                        break;
                    }
                    if Instant::now() > deadline {
                        bail!("wait-state {ptr}: expected {want}, still {got} after {ms} ms");
                    }
                    self.pump(20);
                }
            }
            "wait-for" => self.wait_for(rest)?,
            "wait-delta" => self.wait_delta(rest)?,
            "shot" => self.shot(rest)?,
            // debug builds only: every icon and glyph in a grid (`icon-sheet <png>`)
            #[cfg(debug_assertions)]
            "icon-sheet" => self.icon_sheet(rest)?,
            "assert-text" => {
                let want = unescape(rest);
                let text = self.active_text();
                if !text.contains(&want) {
                    bail!("assert-text failed: {want:?} not found in active editor:\n{text}");
                }
            }
            "assert-no-text" => {
                let want = unescape(rest);
                let text = self.active_text();
                if text.contains(&want) {
                    bail!("assert-no-text failed: {want:?} found in active editor");
                }
            }
            "assert-state" => {
                let (ptr, val) = rest.split_once(char::is_whitespace).context("assert-state <pointer> <json>")?;
                let want: Value = serde_json::from_str(val.trim()).context("assert-state value must be JSON")?;
                let state = self.dump();
                let got = state.pointer(ptr).cloned().unwrap_or(Value::Null);
                if got != want {
                    bail!("assert-state {ptr}: expected {want}, got {got}");
                }
            }
            "dump-painted" => {
                // dump-painted <path.json>: what one paint of the window draws (texts with
                // their size and colour, filled / outlined rects, shadows), for the Forge
                // audits. No rasterising, so it works with --no-render.
                let (size, scale) = (self.size, self.scale);
                self.wb.size = size;
                let mut scene = ferrum_gfx::Scene::new(size, scale);
                self.wb.paint(&mut scene, self.h.cx());
                let hex = |c: ferrum_gfx::Color| {
                    let [r, g, b, a] = c.to_u8();
                    format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
                };
                let rj = |r: Rect| json!([r.x, r.y, r.w, r.h]);
                let items: Vec<Value> = scene
                    .inspect()
                    .into_iter()
                    .map(|p| match p {
                        ferrum_gfx::Painted::Text { layer, text, origin, size, width, color, clip } => {
                            json!({"kind": "text", "layer": layer, "text": text, "x": origin.x, "y": origin.y, "size": size, "width": width, "color": color.map(hex), "clip": rj(clip)})
                        }
                        ferrum_gfx::Painted::Rect { layer, rect, style, clip } => json!({
                            "kind": "rect", "layer": layer, "rect": rj(rect), "fill": hex(style.fill), "border": hex(style.border_color),
                            "borderWidth": style.border_width, "radius": style.radius, "clip": rj(clip),
                        }),
                        ferrum_gfx::Painted::Image { layer, rect, width, height, opacity, clip } => {
                            json!({"kind": "image", "layer": layer, "rect": rj(rect), "width": width, "height": height, "opacity": opacity, "clip": rj(clip)})
                        }
                        ferrum_gfx::Painted::Shadow { layer, rect, blur, clip } => json!({"kind": "shadow", "layer": layer, "rect": rj(rect), "blur": blur, "clip": rj(clip)}),
                        ferrum_gfx::Painted::Line { layer, p0, p1, width, color, clip } => {
                            json!({"kind": "line", "layer": layer, "from": [p0.x, p0.y], "to": [p1.x, p1.y], "width": width, "color": hex(color), "clip": rj(clip)})
                        }
                    })
                    .collect();
                std::fs::write(rest.trim(), serde_json::to_string(&items)?).with_context(|| format!("write {rest}"))?;
            }
            "dump-state" => {
                let s = self.dump();
                std::fs::write(rest, serde_json::to_string_pretty(&s)?).with_context(|| format!("write {rest}"))?;
            }
            "resize" => {
                let v = nums(2)?;
                self.size = Size::new(v[0], v[1]);
                self.event(Event::Resize(self.size));
            }
            "write-file" => {
                let (p, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                std::fs::write(p, unescape(text)).with_context(|| format!("write {p}"))?;
            }
            // Another program removes a file (tests: a file vanishing under an open document).
            "remove-file" => std::fs::remove_file(rest).with_context(|| format!("remove {rest}"))?,
            "mkdir" => std::fs::create_dir_all(rest).with_context(|| format!("mkdir {rest}"))?,
            // Another program renames a file (the workbench is not told: only the watcher and
            // the save's own identity checks can notice).
            "fs-rename" => {
                let (from, to) = rest.split_once(char::is_whitespace).context("fs-rename <from> <to>")?;
                std::fs::rename(from, to.trim()).with_context(|| format!("rename {from}"))?;
            }
            // An explorer rename / move that succeeded: the file is renamed on disk and open
            // documents are rebound as the explorer's completion does (tests: a rename while a
            // save is in flight).
            "explorer-move" => {
                let (from, to) = rest.split_once(char::is_whitespace).context("explorer-move <from> <to>")?;
                // Through the move book, as the explorer does: the rename on disk waits for
                // the lanes of the open documents it moves, then happens (never over a file).
                let cx = self.h.cx();
                self.wb.request_move(cx, &crate::host::HostPath::Local(PathBuf::from(from)), &crate::host::HostPath::Local(PathBuf::from(to.trim())), crate::docs::lane::MoveExec::Script);
            }
            "wait-term" | "assert-term-text" | "assert-no-term-text" => {
                let (ms, want) = if op == "wait-term" {
                    let (ms, w) = rest.split_once(char::is_whitespace).context("wait-term <timeout_ms> <text>")?;
                    (ms.parse::<u64>().context("wait-term <timeout_ms> <text>")?, unescape(w.trim_start()))
                } else {
                    (0, unescape(rest))
                };
                let deadline = Instant::now() + Duration::from_millis(ms);
                loop {
                    let text = crate::terminal::screen_text(&mut self.wb).unwrap_or_default();
                    let has = text.contains(&want);
                    if op == "assert-no-term-text" {
                        if has {
                            bail!("assert-no-term-text failed: {want:?} found in terminal:\n{text}");
                        }
                        break;
                    }
                    if has {
                        break;
                    }
                    if Instant::now() >= deadline {
                        bail!("{op} failed: {want:?} not found in terminal:\n{text}");
                    }
                    self.pump(20);
                }
            }
            "bench-nav-search" => {
                // bench-nav-search <n> <query>: Agent Mode's chat search over the index, one
                // keystroke per run.
                let mut it = rest.split_whitespace();
                let n: usize = it.next().and_then(|s| s.parse().ok()).unwrap_or(50);
                let q = it.next().unwrap_or("parser").to_string();
                println!("{}", crate::agent_mode::nav::bench_search(&mut self.wb, n, &q));
            }
            "bench-paint" => {
                // bench-paint <n> [rebuild]: scene build time per frame (and GPU render when
                // rendering is on). `rebuild` drops the terminal row caches before each frame.
                let n: usize = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(100);
                let rebuild = rest.contains("rebuild");
                let (mut cpu, mut full) = (Vec::with_capacity(n), Vec::with_capacity(n));
                for _ in 0..n {
                    if rebuild {
                        crate::terminal::invalidate_rows(&mut self.wb);
                        if rest.contains("cold") {
                            self.h.cx().text().clear_cache();
                        }
                    }
                    let t0 = Instant::now();
                    self.layout_pass();
                    cpu.push(t0.elapsed().as_secs_f64() * 1000.0);
                    if self.render {
                        let (size, scale) = (self.size, self.scale);
                        let wb = &mut self.wb;
                        if rebuild {
                            crate::terminal::invalidate_rows(wb);
                        }
                        if rebuild && rest.contains("cold") {
                            self.h.cx().text().clear_cache();
                        }
                        let t1 = Instant::now();
                        let _ = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                        full.push(t1.elapsed().as_secs_f64() * 1000.0);
                    }
                }
                let stat = |v: &mut Vec<f64>| -> String {
                    if v.is_empty() {
                        return "n/a".into();
                    }
                    v.sort_by(|a, b| a.total_cmp(b));
                    let q = |f: f64| v[((v.len() - 1) as f64 * f).round() as usize];
                    format!("median {:.3} ms, p95 {:.3} ms, max {:.3} ms", q(0.5), q(0.95), v[v.len() - 1])
                };
                println!("bench-paint {n} frames{}: scene build {}; paint+GPU render+readback {}", if rebuild { " (rows rebuilt)" } else { "" }, stat(&mut cpu), stat(&mut full));
            }
            "assert-term-pixel" => {
                // assert-term-pixel <row> <col> <r> <g> <b>: colour at the centre of a terminal cell.
                let v = nums(5)?;
                let p = crate::terminal::cell_center(&mut self.wb, v[0] as usize, v[1] as usize).context("no terminal cell there")?;
                let (size, scale) = (self.size, self.scale);
                let wb = &mut self.wb;
                let img = self.h.render(size, scale, |scene, cx| wb.paint(scene, cx))?;
                let px = img.pixel((p.x * scale) as u32, (p.y * scale) as u32);
                let want = [v[2] as u8, v[3] as u8, v[4] as u8];
                let diff = (0..3).map(|i| (px[i] as i32 - want[i] as i32).abs()).max().unwrap_or(0);
                if diff > 3 {
                    bail!("assert-term-pixel: cell ({}, {}) is {:?}, expected {:?}", v[0], v[1], &px[..3], want);
                }
            }
            "dialog" => self.dialog_step(rest)?,
            // mark-sheet [theme]: from here on the screen is the agent mark sheet (debug builds)
            #[cfg(debug_assertions)]
            "mark-sheet" => {
                self.mark_sheet = Some(rest.to_string());
                self.layout_pass();
            }
            // chat-term-send <text>: text sent to the newest terminal chat's program through the one
            // function that sends text (`termchat::send_text`: the paste path); `\n` a line break
            // (debug builds only; the test `send_text_goes_through_the_paste_path`)
            #[cfg(debug_assertions)]
            "chat-term-send" => {
                if let Some(id) = self.wb.agent.term.current.clone() {
                    crate::agent::termchat::send_text(&mut self.wb, &id, &unescape(rest));
                }
                self.layout_pass();
            }
            "blur" => self.event(Event::Focus(false)),
            // crash: end the process like a kill (no quit, no shutdown, no journal close).
            "crash" => crate::journal::faults::crash("script"),
            "focus" => self.event(Event::Focus(true)),
            other => bail!("unknown script step `{other}`"),
        }
        Ok(())
    }

    /// `dialog pick <path>...` / `dialog pick-noconfirm <path>...` / `dialog cancel` /
    /// `dialog unavailable [reason]`: answer the (fake) system file dialog, then pump until
    /// the workbench has handled the answer. A `pick` stands for a system dialog that asked
    /// "replace?" itself for a save; `pick-noconfirm` for one that did not.
    fn dialog_step(&mut self, rest: &str) -> Result<()> {
        use ferrum_platform::dialog::FakeAnswer;
        let fake = self.wb.dialogs.fake.clone().context("no fake dialog backend")?;
        let (verb, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let paths = || -> Vec<PathBuf> { args.split_whitespace().map(PathBuf::from).collect() };
        let a = match verb {
            "pick" => FakeAnswer::Pick { paths: paths(), overwrite_confirmed: true },
            "pick-noconfirm" => FakeAnswer::Pick { paths: paths(), overwrite_confirmed: false },
            "cancel" => FakeAnswer::Cancel,
            "unavailable" => FakeAnswer::Unavailable(if args.is_empty() { "scripted".into() } else { args.to_string() }),
            other => bail!("dialog pick|pick-noconfirm|cancel|unavailable, not `{other}`"),
        };
        let was_open = self.wb.dialogs.is_open();
        fake.answer(a);
        if was_open {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.wb.dialogs.is_open() {
                if Instant::now() > deadline {
                    bail!("dialog: the answer was not delivered");
                }
                self.pump(5);
            }
        }
        self.layout_pass();
        Ok(())
    }

    /// `wait-for <timeout ms> <json pointer> <op> <json>` (op: == != >= <= > < contains):
    /// pump background work until the dumped state satisfies the condition.
    fn wait_for(&mut self, rest: &str) -> Result<()> {
        let mut it = rest.splitn(4, char::is_whitespace);
        let (Some(ms), Some(ptr), Some(op), Some(val)) = (it.next(), it.next(), it.next(), it.next()) else {
            bail!("wait-for <ms> <pointer> <op> <json>");
        };
        let ms: u64 = ms.parse().context("wait-for timeout")?;
        let want: Value = serde_json::from_str(val.trim()).context("wait-for value must be JSON")?;
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            let got = self.dump().pointer(ptr).cloned().unwrap_or(Value::Null);
            let num = |v: &Value| v.as_f64().or_else(|| v.as_array().map(|a| a.len() as f64)).or_else(|| v.as_str().map(|s| s.len() as f64));
            let ok = match op {
                "==" => got == want,
                "!=" => got != want,
                ">=" | "<=" | ">" | "<" => match (num(&got), want.as_f64()) {
                    (Some(a), Some(b)) => match op {
                        ">=" => a >= b,
                        "<=" => a <= b,
                        ">" => a > b,
                        _ => a < b,
                    },
                    _ => false,
                },
                "contains" => match (&got, &want) {
                    (Value::String(g), Value::String(w)) => g.contains(w.as_str()),
                    (Value::Array(a), w) => {
                        a.contains(w)
                            || w.as_str().is_some_and(|w| {
                                a.iter().any(|x| x.as_str().map(|x| x.contains(w)).unwrap_or_else(|| x.to_string().contains(w)))
                            })
                    }
                    _ => false,
                },
                other => bail!("wait-for: unknown op {other}"),
            };
            if ok {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("wait-for {ptr} {op} {want} timed out after {ms} ms (got {got})");
            }
            self.pump(15);
        }
    }

    /// wait-delta <ms> <pointer> <n>: pump until the number at `pointer` has grown by at least
    /// `n` since this step began (fails after `ms`). Progress-driven waiting for counters such as
    /// wakes: the deadline only bounds a hang, it never decides a count.
    fn wait_delta(&mut self, rest: &str) -> Result<()> {
        let mut it = rest.split_whitespace();
        let (Some(ms), Some(ptr), Some(n)) = (it.next(), it.next(), it.next()) else {
            bail!("wait-delta <ms> <pointer> <n>");
        };
        let (ms, n): (u64, u64) = (ms.parse().context("wait-delta timeout")?, n.parse().context("wait-delta n")?);
        let read = |r: &mut Self| r.dump().pointer(ptr).and_then(Value::as_u64);
        let start = read(self).with_context(|| format!("wait-delta: {ptr} is not a number"))?;
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            let now = read(self).unwrap_or(start);
            if now >= start + n {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("wait-delta {ptr} +{n} timed out after {ms} ms (grew by {})", now.saturating_sub(start));
            }
            self.pump(15);
        }
    }

    fn active_text(&self) -> String {
        self.wb
            .active_doc_view()
            .map(|(d, _)| d.buffer.text())
            .unwrap_or_default()
    }

    fn dump(&mut self) -> Value {
        // The script's own state dumps (every `wait-for` poll builds one) are test-harness
        // CPU, not the window's: `/process/harnessCpuMs` lets a measurement leave them out.
        let c0 = ferrum_platform::process::thread_cpu_ns().unwrap_or(0);
        let v = self.dump_inner();
        let c1 = ferrum_platform::process::thread_cpu_ns().unwrap_or(0);
        crate::agent_mode::HARNESS_CPU_NS.fetch_add(c1.saturating_sub(c0), std::sync::atomic::Ordering::Relaxed);
        v
    }

    fn dump_inner(&mut self) -> Value {
        let ctx = self.wb.context();
        let mut v = self.wb.dump_state();
        if let Some(o) = v.as_object_mut() {
            o.insert("context".into(), json!(ctx.true_keys()));
            // Milliseconds since the first dump of the process: lets a test relate a counter's
            // growth to real elapsed time (a rate bound) without a clock of its own.
            static T0: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            // The mouse cursor shape last asked for (`Default`, `Pointer`, `Text`, ...).
            o.insert("cursor".into(), json!(format!("{:?}", self.h.cx().cursor_icon())));
            o.insert("nowMs".into(), json!(T0.get_or_init(Instant::now).elapsed().as_millis() as u64));
            o.insert("fonts".into(), json!({ "symbols": self.h.cx().text().symbols_source() }));
            // the software renderer's last frame (`shot`): what it repainted
            if let Some(st) = self.h.software_stats() {
                o.insert("render".into(), json!({"tilesTotal": st.tiles_total, "tilesDirty": st.tiles_dirty, "tilesRepainted": st.tiles_repainted, "pixelsRepainted": st.pixels_repainted, "full": st.full_repaint}));
            }
        }
        v
    }
}

/// Wall-clock cap of one script step: `FERRUM_SCRIPT_STEP_TIMEOUT` seconds, default 120.
fn step_cap() -> Duration {
    std::env::var("FERRUM_SCRIPT_STEP_TIMEOUT")
        .ok()
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .map_or(Duration::from_secs(120), Duration::from_secs_f64)
}

/// The step the script runner is on.
struct StepState {
    index: usize,
    text: String,
    started: std::time::Instant,
}

/// Aborts the process (exit code 124) when one script step runs longer than its cap,
/// after printing the step, the last 50 log lines and every thread's name and CPU time to
/// stderr: a hang in scripted mode can never spin unobserved. The thread sleeps on a
/// condition variable until the current step's deadline (no periodic wakeups).
struct Watchdog {
    state: Arc<(Mutex<Option<StepState>>, Condvar)>,
}

impl Watchdog {
    fn start(cap: Duration) -> Watchdog {
        let state: Arc<(Mutex<Option<StepState>>, Condvar)> = Arc::new((Mutex::new(None), Condvar::new()));
        let s = state.clone();
        let spawned = std::thread::Builder::new().name("ferrum-watchdog".into()).spawn(move || {
            let (lock, cv) = &*s;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let wait = match g.as_ref() {
                    None => cap,
                    Some(st) => match cap.checked_sub(st.started.elapsed()) {
                        Some(left) if !left.is_zero() => left,
                        _ => {
                            report_hang(st, cap);
                            std::process::exit(124);
                        }
                    },
                };
                g = cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner()).0;
            }
        });
        if spawned.is_err() {
            log::warn!("script: could not start the step watchdog");
        }
        Watchdog { state }
    }

    fn step(&self, index: usize, text: &str) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(StepState { index, text: text.to_string(), started: std::time::Instant::now() });
    }
}

fn report_hang(st: &StepState, cap: Duration) {
    let mut out = format!(
        "ferrum --script: step {} exceeded the {:.0} s cap (running {:.1} s): {}\n--- last log lines ---\n",
        st.index,
        cap.as_secs_f64(),
        st.started.elapsed().as_secs_f64(),
        st.text
    );
    let n = crate::applog::len();
    for l in crate::applog::lines(n.saturating_sub(50), n) {
        out.push_str(&l);
        out.push('\n');
    }
    out.push_str("--- threads (name, utime+stime ticks) ---\n");
    match std::fs::read_dir("/proc/self/task") {
        Ok(dir) => {
            for t in dir.flatten() {
                let p = t.path();
                let name = std::fs::read_to_string(p.join("comm")).unwrap_or_default();
                let ticks = std::fs::read_to_string(p.join("stat"))
                    .ok()
                    .and_then(|s| {
                        // Fields after the ")" of the command name: utime is 14th, stime 15th overall.
                        let rest = s.rsplit_once(')')?.1.split_whitespace().collect::<Vec<_>>();
                        Some(rest.get(11)?.parse::<u64>().ok()? + rest.get(12)?.parse::<u64>().ok()?)
                    })
                    .map_or_else(|| "?".to_string(), |t| t.to_string());
                out.push_str(&format!("{} {} {}\n", t.file_name().to_string_lossy(), name.trim(), ticks));
            }
        }
        Err(_) => out.push_str("(thread list not available on this platform)\n"),
    }
    eprint!("{out}");
}

/// Run the scripted headless mode. Returns the process exit code.
pub fn run(opts: ScriptOptions, mut start: StartOptions) -> Result<i32> {
    // The user's renderer setting reaches the offscreen renderer like it reaches the window.
    let backend = crate::renderer::configured(&ferrum_workspace::Settings::load_default(None));
    let mut h = Headless::with_backend(TextConfig::default(), backend).context("creating the offscreen renderer")?;
    let signal = Arc::new(Signal { flag: Mutex::new(false), cv: Condvar::new() });
    let s2 = signal.clone();
    let waker: crate::workbench::Waker = Arc::new(move || {
        let mut g = s2.flag.lock().unwrap_or_else(|e| e.into_inner());
        *g = true;
        s2.cv.notify_all();
    });
    start.headless = true;
    start.size = Some(opts.size);
    let wb = Workbench::new(start, waker, h.cx());
    let mut r = Runner {
        wb,
        h,
        signal,
        size: opts.size,
        scale: opts.scale,
        render: opts.render,
        scene: Scene::new(opts.size, opts.scale),
        #[cfg(debug_assertions)]
        mark_sheet: None,
    };
    let _ = r.cx();
    r.layout_pass();
    r.settle();
    let mut code = 0;
    if let Some(p) = &opts.script {
        let text = std::fs::read_to_string(p).with_context(|| format!("read script {}", p.display()))?;
        let trace = std::env::var("FERRUM_SCRIPT_TRACE").is_ok_and(|v| v == "1");
        let watchdog = Watchdog::start(step_cap());
        for (n, line) in text.lines().enumerate() {
            // a termination signal quit the window (journals kept): the script ends there
            if r.wb.signal_exit {
                break;
            }
            watchdog.step(n + 1, line);
            if trace {
                eprintln!("script step {}: {line}", n + 1);
            }
            if let Err(e) = r.step(line) {
                eprintln!("script line {}: {e:#}", n + 1);
                code = 1;
                break;
            }
        }
        watchdog.step(text.lines().count() + 1, "(end of script: screenshot, session save, shutdown)");
    }
    if let Some(out) = &opts.screenshot {
        r.shot(&out.to_string_lossy())?;
    }
    r.wb.save_session();
    let waited = r.wb.shutdown_services();
    // The end of a script is not a crash (that is the `crash` step): like a quit after the
    // user decided, no journal of this session is left behind, so runs stay independent.
    // ... unless the user quit with "Quit and Keep Changes" (journals stay on purpose).
    if !r.wb.keep_journals_at_exit {
        r.wb.journal.remove_session_files();
    }
    if let Ok(p) = std::env::var("FERRUM_REPORT_QUIT_MS_TO") {
        let _ = std::fs::write(p, waited.as_millis().to_string());
    }
    // Give the background state writer a moment.
    std::thread::sleep(Duration::from_millis(50));
    Ok(code)
}

impl Workbench {
    /// dump-state `/titleBar/back` (0) or `/titleBar/forward` (1).
    fn nav_button_dump(&self, i: usize) -> Value {
        let b = self.title_paint.nav.map(|n| n[i]);
        json!({
            "visible": b.is_some(),
            "rect": b.map(|(r, _)| rect_json(r)),
            "enabled": b.is_some_and(|(_, on)| on),
            "hover": self.hover == Some(Hit::TitleNav(i as u8)),
            "label": if i == 0 { "Go Back" } else { "Go Forward" },
        })
    }

    /// No background work pending (used by `settle`).
    pub fn is_idle(&self) -> bool {
        if self.docs.busy() {
            return false;
        }
        // A language server's workspace edit still applying (file operations run on threads).
        if !self.lsp.0.borrow().edit_jobs.is_empty() {
            return false;
        }
        if self.docs.iter().any(|d| d.syntax.as_ref().is_some_and(|s| s.is_busy())) {
            return false;
        }
        // Word wrap still being completed progressively (one step per frame).
        if self.groups.iter().any(|g| g.active_view().is_some_and(|v| v.dm.pending() || v.wrap_note.is_some())) {
            return false;
        }
        // Fold ranges being computed (worker or language server).
        if self.folding.docs.values().any(|r| r.requested.is_some()) {
            return false;
        }
        if let Some(ws) = &self.workspace {
            if ws.finder.is_indexing() || ws.tree.has_pending_ops() || ws.tree.visible_rows().iter().any(|r| r.loading) {
                return false;
            }
            if let Some(q) = &self.quick
                && matches!(q.mode, crate::quick_input::QuickMode::Files)
                && !q.text().is_empty()
            {
                let (query, _) = crate::quick_input::split_line_suffix(q.text().trim());
                if ws.finder.results_with_query(1).0 != query.trim() {
                    return false;
                }
            }
        }
        // The remote host: connecting, its folder / settings answers, read-only file loads.
        if let Some(r) = self.host.remote() {
            use crate::host::Phase;
            if matches!(r.phase, Phase::Opening | Phase::Installing | Phase::Connecting) || r.settings_pending {
                return false;
            }
            if r.phase == Phase::Connected && r.folder.is_some() && self.workspace.is_none() {
                return false;
            }
        }
        !crate::host::preview::busy(self)
    }

    /// JSON snapshot of the UI state for scripted tests.
    pub fn dump_state(&mut self) -> Value {
        self.with_active(|v, d, _| {
            if v.find.visible {
                let caret = v.sels.primary().start();
                if v.find.refresh(d, caret) {
                    v.find.sync_current(&v.sels);
                }
            }
        });
        let history = json!({
            "lastRevert": self.last_revert.clone(),
            "openHolds": self.open_holds(),
            "outputTail": crate::applog::lines(crate::applog::len().saturating_sub(3), crate::applog::len()),
        });
        let active = self.active_doc_view().map(|(d, v)| {
            let b = &d.buffer;
            let cursors: Vec<Value> = v
                .sels
                .iter()
                .map(|s| {
                    let p = b.offset_to_point(s.head);
                    json!({ "line": p.row + 1, "col": b.slice(b.line_start(p.row)..s.head).chars().count() + 1 })
                })
                .collect();
            let selections: Vec<String> = v
                .sels
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| b.slice(s.range()).into_owned())
                .collect();
            let vp = v.vpos(b, v.sels.primary().head);
            let caret_v = json!({ "line": vp.line + 1, "sub": vp.sub, "vrow": vp.vrow });
            json!({
                "path": d.host_path().map(|p| p.display()),
                "remote": d.is_remote(),
                "saving": self.docs.save_pending(d.id),
                "title": d.title(),
                "dirty": d.shows_dirty(),
                "language": d.language.id,
                "lineCount": b.len_lines(),
                "eol": format!("{:?}", b.line_ending()),
                "encoding": format!("{:?}", b.encoding()),
                "readOnly": d.read_only,
                "virtual": d.is_virtual(),
                "deleted": d.deleted_on_disk,
                "rereadFailed": self.docs.reread_failure(d.id).is_some(),
                "tabTitle": crate::tabs::tab_title(&self.docs, d.id),
                "conflict": d.conflict,
                // (The length last OBSERVED on disk: of the file that differs, while it does.)
                "diskBytes": d.disk_now.or(d.disk).map(|s| s.len),
                "text": (b.len_bytes() <= 65536).then(|| b.text()),
                "bytes": b.len_bytes(),
                // A big document's ends (its text is not dumped).
                "head": (b.len_bytes() > 65536).then(|| b.rope().chars().take(200).collect::<String>()),
                "tail": (b.len_bytes() > 65536).then(|| { let r = b.rope(); r.slice(r.len_chars().saturating_sub(200)..).to_string() }),
                "attribution": crate::workbench::history::attribution_json(b),
                "authorBytes": crate::workbench::history::author_bytes_json(b),
                "undoNode": b.current_undo_node().0,
                "undoBranches": b.undo_branches().iter().map(|br| json!({ "node": br.node.0, "preview": br.preview, "marked": br.marked })).collect::<Vec<_>>(),
                "loaded": d.is_ready(),
                "hl": { "live": d.syntax.is_some(), "parked": d.syntax_parked, "lines": d.highlighted_lines() },
                "cursors": cursors,
                "selections": selections,
                "scrollTop": v.scroll.value(),
                "scrollX": v.scroll_x,
                "display": {
                    "wrap": v.dm.wrap().map(|w| w.width),
                    "visualRows": v.total_rows(d),
                    "caret": caret_v,
                    "pending": v.dm.pending(),
                    "note": v.wrap_note,
                    "rows": v.lines.iter().map(|l| json!([l.row + 1, l.sub])).collect::<Vec<_>>(),
                    "rowText": v.lines.iter().map(|l| b.slice(l.line_start + l.win.start..l.line_start + if l.wrapped { l.seg_end } else { l.len }).into_owned()).take(200).collect::<Vec<_>>(),
                    "folds": v.folds.collapsed.iter().map(|f| json!([f.0 + 1, f.1 + 1])).collect::<Vec<_>>(),
                    "lastCost": v.dm.last_cost,
                    "lineH": v.geo.line_h,
                    "adv": v.geo.adv,
                    "text": [v.geo.text.x, v.geo.text.y, v.geo.text.w, v.geo.text.h],
                    "foldLane": [v.geo.fold_lane.x, v.geo.fold_lane.y, v.geo.fold_lane.w, v.geo.fold_lane.h],
                    "minimap": [v.geo.minimap.x, v.geo.minimap.y, v.geo.minimap.w, v.geo.minimap.h],
                    "foldMarkers": v.fold_markers.iter().map(|(r, l)| json!([r.x, r.y, r.w, r.h, l + 1])).collect::<Vec<_>>(),
                    "gutterHover": v.gutter_hover,
                    "lineTags": v.line_tags.iter().map(|(r, l, t)| json!({ "line": l + 1, "text": t, "rect": [r.x, r.y, r.w, r.h] })).collect::<Vec<_>>(),
                },
                "minimapState": {
                    "rect": [v.geo.minimap.x, v.geo.minimap.y, v.geo.minimap.w, v.geo.minimap.h],
                    "hover": v.minimap.hover,
                    "paused": v.minimap.paused,
                    "lastUs": v.minimap.last_us,
                    "lastBands": v.minimap.last_bands,
                    "layout": v.minimap.layout.map(|l| json!({ "first": l.first, "rows": l.rows, "sampled": l.sampled, "sliderTop": l.slider_top, "sliderH": l.slider_h, "rowH": l.row_h })),
                },
                "find": {
                    "visible": v.find.visible,
                    "query": v.find.query(),
                    "matches": v.find.matches.len(),
                    "current": v.find.current,
                    "label": v.find.count_label(),
                    "total": v.find.total,
                    "searching": v.find.progress().is_some(),
                    "progress": v.find.progress().map(|(a, b)| json!([a, b])),
                    "replaceVisible": v.find.replace_visible,
                    "tips": v.find.tips().iter().filter_map(|(r, h)| Some(json!({"tip": self.find_tip(*h)?, "rect": [r.x, r.y, r.w, r.h]}))).collect::<Vec<_>>(),
                },
            })
        });
        let tabs: Vec<Value> = self
            .groups
            .iter()
            .enumerate()
            .flat_map(|(gi, g)| {
                g.tabs.iter().enumerate().map(move |(ti, t)| (gi, ti, g.active == ti, t))
            })
            .map(|(gi, _ti, act, t)| {
                let d = t.doc().and_then(|d| self.docs.get(d));
                json!({
                    "kind": t.kind_name(),
                    "group": gi,
                    "title": d.map(|d| d.title()).or_else(|| t.pane_kind().map(|_| t.title(&self.docs))),
                    "path": d.and_then(|d| d.host_path().map(|p| p.display())),
                    "dirty": d.is_some_and(|d| d.shows_dirty()),
                    "deleted": d.is_some_and(|d| d.deleted_on_disk),
                    "preview": t.preview,
                    "active": act,
                })
            })
            .collect();
        let quick = self.quick.as_ref().map(|q| {
            // The secret step: its length only, never the value (`text` is always "").
            if let Some(secret) = &q.secret {
                return json!({
                    "mode": q.mode.name(),
                    "secret": true,
                    "len": secret.len(),
                    "text": "",
                    "message": q.message,
                    "rect": q.dump_rects()["rect"],
                    "input": q.dump_rects()["input"],
                });
            }
            json!({
                "mode": q.mode.name(),
                // An invite link in the box (the join prompt) is a secret.
                "text": if q.text().contains("ferrum://") && q.text().contains("k=") { "<redacted>".to_string() } else { q.text().to_string() },
                "message": q.message,
                // what the empty box says the list is
                "placeholder": q.input.placeholder,
                "items": q.items.iter().take(30).map(|i| i.label.clone()).collect::<Vec<_>>(),
                "ids": q.items.iter().take(30).map(|i| i.id.clone()).collect::<Vec<_>>(),
                "descriptions": q.items.iter().take(30).map(|i| i.description.clone()).collect::<Vec<_>>(),
                // the line under a row's name
                "details": q.items.iter().take(30).map(|i| i.detail.clone()).collect::<Vec<_>>(),
                "selected": q.selected,
                "rect": q.dump_rects()["rect"],
                "input": q.dump_rects()["input"],
                "rows": q.dump_rects()["rows"],
            })
        });
        let sidebar_views: Vec<Value> = (0..self.sidebar.views.len())
            .map(|i| {
                crate::workbench::views::with_sidebar(self, i, |v, _| json!({ "id": v.id(), "title": v.title(), "state": v.dump_state() }))
                    .unwrap_or(Value::Null)
            })
            .collect();
        let aux_views: Vec<Value> = (0..self.aux.views.len())
            .map(|i| crate::workbench::views::with_aux(self, i, |v, _| json!({ "id": v.id(), "state": v.dump_state() })).unwrap_or(Value::Null))
            .collect();
        let panel_views: Vec<Value> = (0..self.panel.views.len())
            .map(|i| {
                crate::workbench::views::with_panel(self, i, |v, _| json!({ "id": v.id(), "state": v.dump_state() }))
                    .unwrap_or(Value::Null)
            })
            .collect();
        let toasts: Vec<Value> = self.toasts.dump(self.toast_area(), &self.m, &self.theme);
        let status_rects: serde_json::Map<String, Value> = self
            .status
            .items()
            .iter()
            .filter_map(|i| self.status.rect_of(&i.id).map(|r| (i.id.clone(), json!([r.x, r.y, r.w, r.h]))))
            .collect();
        let mut out = json!({
            "panelViews": panel_views,
            "rects": { "aux": [self.layout.aux.x, self.layout.aux.y, self.layout.aux.w, self.layout.aux.h], "sidebar": [self.layout.sidebar.x, self.layout.sidebar.y, self.layout.sidebar.w, self.layout.sidebar.h] },
            "active": active,
            "tabs": tabs,
            "activeGroup": self.active_group,
            "groups": self.groups.len(),
            // The editor groups with their tab rects (`/groups` is the count).
            "editorGroups": self.groups.iter().enumerate().map(|(i, g)| json!({
                "rect": rect_json(g.rect),
                "strip": rect_json(g.strip),
                "body": rect_json(g.body),
                "split": rect_json(g.split_button()),
                "active": i == self.active_group,
                "tabs": g.tab_dump(&self.docs),
            })).collect::<Vec<_>>(),
            "breadcrumbs": crate::workbench::breadcrumbs::dump(self),
            "breadcrumbSegments": self.breadcrumbs.iter().filter(|(g, _, _)| *g == self.active_group).map(|(_, r, s)| json!({ "label": s.label, "rect": rect_json(*r) })).collect::<Vec<_>>(),
            "focus": match self.focus { Focus::Editor => "editor", Focus::Sidebar => "sidebar", Focus::Panel => "panel", Focus::Aux => "aux", Focus::Pane => "pane" },
            "quickInput": quick,
            "modal": self.modal.as_ref().map(|m| json!({
                "message": m.message,
                "detail": m.detail,
                "buttons": m.buttons,
                "default": m.buttons.get(m.default),
                "selected": m.buttons.get(m.selected),
                "dangerous": m.buttons.iter().enumerate().filter(|(i, _)| m.is_dangerous(*i)).map(|(_, b)| b.clone()).collect::<Vec<_>>(),
                "irreversible": m.buttons.iter().enumerate().filter(|(i, _)| m.is_irreversible(*i)).map(|(_, b)| b.clone()).collect::<Vec<_>>(),
                "background": m.background,
                "guarded": m.guarded(self.clock.now()),
                "primary": m.buttons.get(m.selected),
                "rects": m.button_rects(),
                "enabled": (0..m.buttons.len()).map(|i| m.button_enabled(i)).collect::<Vec<_>>(),
                "summary": m.summary.as_ref().map(|s| s.dump()),
                "focusOnDetailsToggle": m.summary.is_some() && m.toggle_slot() == Some(m.selected),
                // The trust dialog's Learn more and safety notes.
                "learnMore": m.learn_more.is_some(),
                "expanded": m.expanded,
                "notes": m.notes,
                "check": m.dump_check(),
                "field": m.dump_field(),
                "focusOnLearnMore": m.learn_more.is_some() && m.toggle_slot() == Some(m.selected),
                "rect": m.dump_layout()["rect"],
                "learnMoreRect": m.dump_layout()["learnMoreRect"],
                "moreLines": m.dump_layout()["moreLines"],
            })),
            "modalQueue": self.modal_queue.iter().map(|m| m.message.clone()).collect::<Vec<_>>(),
            "trust": { "trusted": self.is_trusted(), "decided": self.trust.decided },
            "pendingQuit": self.pending_quit,
            "docCount": self.docs.iter().count(),
            "docs": self.docs.ids().into_iter().filter_map(|i| self.docs.get(i)).map(|d| json!({ "title": d.title(), "path": d.host_path().map(|p| p.display()), "remote": d.is_remote(), "dirty": d.is_dirty(), "virtual": d.is_virtual(), "deleted": d.deleted_on_disk, "text": (d.buffer.len_bytes() <= 65536).then(|| d.buffer.text()), "undo": d.buffer.undo_depth(), "redo": d.buffer.redo_depth(), "version": d.buffer.version(), "oplog": crate::workbench::history::log_stats_json(&d.buffer), "syntax": doc_syntax_json(d) })).collect::<Vec<_>>(),
            "history": history,
            "docEvents": self.bus.log.iter().cloned().collect::<Vec<_>>(),
            "contextMenu": self.context_menu.as_ref().map(|m| m.entries.iter().filter_map(|e| match e {
                crate::menu::MenuEntry::Item { label, .. } => Some(label.clone()),
                _ => None,
            }).collect::<Vec<_>>()),
            "contextMenuSelected": self.context_menu.as_ref().and_then(|m| m.selected),
            // The open popup menu (a context menu, else a menu bar dropdown): its rects.
            "popupMenu": self.context_menu.as_ref().or(self.menu_open.as_ref().map(|(_, m)| m)).map(|pm| pm.dump(&self.m)),
            "menuOpen": self.menu_open.as_ref().map(|(i, _)| self.menu_titles[*i]),
            "sidebarVisible": self.sidebar.visible,
            "sidebarActive": self.sidebar.active_id(),
            "sidebarViews": sidebar_views,
            "panelVisible": self.panel.visible,
            "panelActive": self.panel.active_id(),
            "theme": self.theme.name,
            // The region rects as [x, y, w, h] and the density metrics.
            "layout": {
                "title": rect_json(self.layout.titlebar),
                "activity": rect_json(self.layout.activity),
                "sidebar": rect_json(self.layout.sidebar),
                "editor": rect_json(self.layout.editor_area),
                "groups": self.layout.groups.iter().map(|r| rect_json(*r)).collect::<Vec<_>>(),
                "panel": rect_json(self.layout.panel),
                "aux": rect_json(self.layout.aux),
                "status": rect_json(self.layout.status),
                "sashes": {
                    "sidebar": rect_json(self.layout.sidebar_sash),
                    "aux": rect_json(self.layout.aux_sash),
                    "panel": rect_json(self.layout.panel_sash),
                    "groups": self.layout.group_sashes.iter().map(|r| rect_json(*r)).collect::<Vec<_>>(),
                },
                "gap": self.gap(),
                "density": self.m.density.name(),
                "rowH": self.m.row_h,
                "tabH": self.m.tab_h,
                "tabStripH": self.m.tab_strip_h,
                "panelHeaderH": self.m.panel_header_h,
            },
            "activityBar": {
                "buttons": (0..self.activity_count()).map(|slot| (slot, self.activity_slot_view(slot))).map(|(slot, v)| json!({
                    "id": match v { Ok(i) => self.sidebar.ids.get(i).copied().unwrap_or(""), Err(k) => if k == 0 && self.sidebar.index_of("workbench.view.search").is_none() { "workbench.view.search" } else { "workbench.view.scm" } },
                    "badge": v.ok().and_then(|i| self.sidebar.views.get(i)).and_then(|v| v.as_ref()).is_some_and(|v| v.badge().is_some() || (v.id() == crate::agent::customize::VIEW_ID && crate::agent::customize::needs_attention(self).is_some())),
                    "rect": rect_json(self.activity_button(slot)),
                    "active": v.is_ok_and(|i| self.sidebar.visible && self.sidebar.active == i),
                    "hover": self.hover == Some(Hit::Activity(slot)),
                })).collect::<Vec<_>>(),
                "manage": rect_json(self.activity_manage_button()),
                "agentTooltip": crate::agent::customize::TOOLTIP,
                "agentAttention": crate::agent::customize::needs_attention(self),
            },
            "zoom": self.zoom_level,
            "editorFontSize": self.m.editor_font,
            "workspace": self.workspace.as_ref().map(|w| w.root.display()),
            "renderer": crate::renderer::dump(self.renderer.info),
            "notifications": self.toasts.list.iter().map(|t| t.message.clone()).collect::<Vec<_>>(),
            "status": self.status.items().iter().map(|i| i.text.clone()).collect::<Vec<_>>(),
            "statusById": self.status.items().iter().map(|i| (i.id.clone(), Value::from(i.text.clone()))).collect::<serde_json::Map<String, Value>>(),
            "statusTooltips": self.status.items().iter().map(|i| (i.id.clone(), Value::from(i.tooltip.clone()))).collect::<serde_json::Map<String, Value>>(),
            "statusBackgrounds": self.status.items().iter().map(|i| (i.id.clone(), i.background.map(|c| Value::from(format!("{c:?}"))).unwrap_or(Value::Null))).collect::<serde_json::Map<String, Value>>(),
            "chord": crate::keymap::format_label(&self.chord),
            "lsp": crate::lsp::dump_state(self),
            "scm": crate::scm::dump(self),
            "quitRequested": self.quit_requested,
            "redraws": self.redraws,
            "drag": self.drag.is_some() || self.groups.iter().any(|g| g.tabs.iter().filter_map(|t| t.view()).any(|v| v.drag.is_some())),
            "autoscrollTimer": self.timers.list.iter().any(|t| t.1 == TIMER_AUTOSCROLL),
            "blink": { "armed": self.timers.list.iter().any(|t| t.1 == crate::workbench::TIMER_BLINK), "on": self.blink.on },
            "wakes": self.wakes,
        });
        out["tooltip"] = json!({
            "shown": self.tip.shown.as_ref().map(|s| s.lines.join("\n")),
            "rect": self.tip.shown.as_ref().map(|s| json!([s.rect.x, s.rect.y, s.rect.w, s.rect.h])),
            "target": self.tip.target.as_ref().map(|t| t.text.clone()),
            "armed": self.timers.list.iter().any(|t| t.1 == crate::workbench::TIMER_TOOLTIP),
        });
        out["newWindowsRequested"] = json!(self.new_windows_requested);
        out["benchType"] = self.bench_type.clone().unwrap_or(Value::Null);
        out["terminalDefault"] = crate::terminal::default_shell_json(self);
        out["toasts"] = Value::Array(toasts);
        out["dialog"] = self.dialogs.dump();
        out["timers"] = json!(self.timers.list.iter().map(|t| t.1).collect::<Vec<_>>());
        out["journal"] = self.journal.dump(&self.docs);
        out["statusRects"] = Value::Object(status_rects);
        out["remote"] = crate::host::ui::dump(self);
        out["components"] = crate::components::dump(self);
        out["features"] = crate::features::dump(self);
        out["extensions"] = crate::extensions_view::dump(self);
        out["featuresRefused"] = json!(crate::features::refused_sites());
        out["urlHandler"] = self.url_handler.as_ref().and_then(|r| r.recorded()).map_or(Value::Null, |calls| json!({"calls": calls}));
        out["firstStart"] = Value::Bool(crate::features::first_start());
        out["collab"] = crate::collab::dump(self);
        out["title"] = Value::from(self.window_title.clone());
        out["agent"] = crate::agent::dump(self);
        out["vault"] = crate::vault::dump(self);
        // Agent Mode
        out["mode"] = Value::from(self.mode.name());
        out["firstRun"] = crate::agent_mode::firstrun::dump(self);
        out["agentMode"] = crate::agent_mode::dump(self);
        let (project, scratch) = crate::agent_mode::scratch::dump(self);
        out["agentMode"]["project"] = project;
        out["agentMode"]["scratch"] = scratch;
        out["chat"] = crate::agent::chat::dump_chat(self);
        out["dropdown"] = self.dropdown.as_ref().map_or(Value::Null, |d| d.dump());
        out["process"] = crate::agent_mode::dump_process(self);
        if self.mode == crate::agent_mode::WindowMode::Agent {
            let col = crate::agent_mode::layout::column(self, self.layout.aux_content);
            out["layout"]["nav"] = rect_json(self.layout.sidebar);
            out["layout"]["centre"] = rect_json(self.layout.aux);
            out["layout"]["pane"] = rect_json(self.layout.pane);
            out["layout"]["column"] = rect_json(col);
        }
        out["titleBar"] = json!({
            "commandCenter": {
                "visible": self.title_paint.command_center.is_some(),
                "rect": self.title_paint.command_center.map(rect_json),
                "text": self.title_paint.command_center.map(|_| self.title_paint.command_center_text.clone()),
                "hover": self.hover == Some(Hit::CommandCenter),
            },
            "titleText": self.title_paint.title_text,
            "menus": self.title_paint.menus.iter().map(|r| rect_json(*r)).collect::<Vec<_>>(),
            "back": self.nav_button_dump(0),
            "forward": self.nav_button_dump(1),
            "controls": self.title_controls().iter().map(|(r, h)| json!({
                "id": match h { Hit::TitleOpenInEditor => "openInEditor", Hit::TitleNavToggle => "navToggle", Hit::TitleNewChat => "newChat", Hit::TitleShare => "share", Hit::TitleAvatars => "avatars", Hit::TitleChat => "chat", Hit::TitleAgentMode => "agentMode", Hit::TitleLayout(0) => "sidebar", Hit::TitleLayout(1) => "panel", _ => "auxiliaryBar" },
                "rect": [r.x, r.y, r.w, r.h],
                "hover": self.hover == Some(*h),
            })).collect::<Vec<_>>(),
            "agentMode": self.title_controls().iter().find(|(_, h)| *h == Hit::TitleAgentMode).map(|(r, _)| json!([r.x, r.y, r.w, r.h])),
            "chatBadge": crate::agent::attention_count(self),
        });
        out["chromeFocus"] = crate::workbench::chrome_focus::dump(self);
        out["panelHeader"] = json!({
            "tabs": self.panel_paint.tabs.iter().map(|(r, t, a)| json!({ "title": t, "rect": rect_json(*r), "active": a, "weight": if *a { 600 } else { 400 } })).collect::<Vec<_>>(),
            "underline": self.panel_paint.underline.map(rect_json),
        });
        out["welcome"] = crate::workbench::welcome::dump(self);
        out["settingsEditor"] = crate::settings_ui::dump(self);
        out["auxVisible"] = Value::from(self.aux.visible);
        // The collaboration Session view's state wherever it is (side bar for the host, the
        // secondary side bar for a guest).
        let session_view = out["sidebarViews"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(aux_views.iter())
            .find(|v| v["id"] == crate::collab::ui::VIEW_ID)
            .map(|v| v["state"].clone())
            .unwrap_or(Value::Null);
        out["sessionView"] = session_view;
        out["auxViews"] = Value::from(aux_views);
        out["auxWidth"] = Value::from(self.layout.aux.w);
        out["folding"] = self.folding_dump();
        out["foldMemos"] = json!(self.store.state.folds.iter().map(|(k, v)| (k.clone(), json!(v.folds))).collect::<serde_json::Map<String, Value>>());
        out
    }
}
