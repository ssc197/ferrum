//! Scripted WINDOWED mode: `ferrum --script FILE --windowed` (or `FERRUM_SCRIPT_WINDOWED=1`).
//!
//! The same script language as the headless runner (see `script.rs`), but the steps run on a
//! timer inside the real event loop of a real window: events are injected into the running
//! workbench, frames are painted and presented by the real software / GPU presenter, and
//! `shot` / `assert-presented` read back the buffer that was presented. The exit code is the
//! headless one: 0 when every step passed, 1 on the first failing step.
//!
//! Steps: `key`, `type`, `text`, `click` / `dblclick` / `rclick` / ..., `move`, `drag`,
//! `scroll`, `cmd`, `wait <ms>`, `settle`, `wait-for <ms> <ptr> <op> <json>`,
//! `wait-state [ms] <ptr> <json>`, `assert-text`, `assert-no-text`, `assert-state`,
//! `dump-state`, `write-file`, `blur`, `focus`, `resize w h` (asks the window manager),
//! `maximize`, `restore`, `shot out.png` (the presented buffer), `assert-presented`
//! (the presented buffer equals a from-scratch render of the same scene), `quit`.

use crate::workbench::Workbench;
use anyhow::{Context as _, Result, bail};
use ferrum_gfx::{Cx, Event, Key, Keystroke, Modifiers, MouseButton, Point, RgbaImage, Scene, Size};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

/// Timer id of the script driver (the app's other timers are 999 and the workbench's).
pub const TIMER_SCRIPT: u64 = 998;
const TICK: Duration = Duration::from_millis(15);
/// Whole-script safety deadline: a stuck script must not leave a window open on the desktop.
const SCRIPT_DEADLINE: Duration = Duration::from_secs(120);

static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

/// Exit code to use once the window closed (0 unless a step failed).
pub fn exit_code() -> i32 {
    EXIT_CODE.load(Ordering::SeqCst)
}

enum Wait {
    Until(Instant),
    Settle { since: Instant },
    State { ptr: String, op: String, want: Value, deadline: Instant, what: String },
    Frame { shot: Option<String>, deadline: Instant },
}

pub struct WinScript {
    lines: Vec<String>,
    next: usize,
    wait: Option<Wait>,
    scene: Scene,
    started: Instant,
    done: bool,
}

fn unescape(s: &str) -> String {
    s.replace("\\n", "\n").replace("\\t", "\t")
}

impl WinScript {
    pub fn load(path: &std::path::Path) -> Result<WinScript> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read script {}", path.display()))?;
        Ok(WinScript {
            lines: text.lines().map(str::to_string).collect(),
            next: 0,
            wait: None,
            scene: Scene::new(Size::new(1.0, 1.0), 1.0),
            started: Instant::now(),
            done: false,
        })
    }

    /// Arm the first tick (call from `AppHandler::init`).
    pub fn start(cx: &mut Cx) {
        cx.request_timer(Duration::from_millis(300), TIMER_SCRIPT);
    }

    fn fail(&mut self, wb: &mut Workbench, cx: &mut Cx, msg: String) {
        eprintln!("script line {}: {msg}", self.next);
        EXIT_CODE.store(1, Ordering::SeqCst);
        self.finish(wb, cx);
    }

    fn finish(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        self.done = true;
        wb.save_session();
        wb.quit_unattended(cx); // the script's end decides nothing about unsaved work
    }

    /// Paint into a scratch scene so hit regions / line layouts are current (like the headless
    /// runner's layout pass); the real frame is painted by the event loop.
    fn layout_pass(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        let size = cx.size();
        wb.size = size;
        self.scene.clear(size, cx.scale_factor());
        wb.paint(&mut self.scene, cx);
    }

    fn event(&mut self, wb: &mut Workbench, cx: &mut Cx, ev: Event) {
        wb.handle_event(ev, cx);
        self.layout_pass(wb, cx);
    }

    fn dump(wb: &mut Workbench) -> Value {
        let ctx = wb.context();
        let mut v = wb.dump_state();
        if let Some(o) = v.as_object_mut() {
            o.insert("context".into(), json!(ctx.true_keys()));
        }
        v
    }

    /// Run by the script timer (and re-armed here): executes steps until one has to wait.
    pub fn tick(&mut self, wb: &mut Workbench, cx: &mut Cx) {
        if self.done {
            return;
        }
        if self.started.elapsed() > SCRIPT_DEADLINE {
            return self.fail(wb, cx, "script deadline exceeded".into());
        }
        loop {
            if let Some(w) = self.wait.take() {
                match self.poll_wait(w, wb, cx) {
                    Ok(None) => {}
                    Ok(Some(w)) => {
                        self.wait = Some(w);
                        cx.request_timer(TICK, TIMER_SCRIPT);
                        return;
                    }
                    Err(e) => return self.fail(wb, cx, format!("{e:#}")),
                }
            }
            let Some(line) = self.lines.get(self.next).cloned() else {
                return self.finish(wb, cx);
            };
            self.next += 1;
            match self.step(&line, wb, cx) {
                Ok(()) => {}
                Err(e) => return self.fail(wb, cx, format!("{e:#}")),
            }
            if self.done {
                return;
            }
            if self.wait.is_some() {
                cx.request_timer(TICK, TIMER_SCRIPT);
                return;
            }
        }
    }

    /// Returns `Ok(None)` when the wait is over, `Ok(Some(w))` to keep waiting.
    fn poll_wait(&mut self, w: Wait, wb: &mut Workbench, cx: &mut Cx) -> Result<Option<Wait>> {
        let now = Instant::now();
        match w {
            Wait::Until(t) => Ok((now < t).then_some(Wait::Until(t))),
            Wait::Settle { since } => {
                let quiet = now.duration_since(since) > Duration::from_millis(80);
                if quiet && wb.is_idle() { Ok(None) } else { Ok(Some(Wait::Settle { since })) }
            }
            Wait::State { ptr, op, want, deadline, what } => {
                let got = Self::dump(wb).pointer(&ptr).cloned().unwrap_or(Value::Null);
                if cond(&got, &op, &want)? {
                    return Ok(None);
                }
                if now >= deadline {
                    bail!("{what} timed out (got {got})");
                }
                Ok(Some(Wait::State { ptr, op, want, deadline, what }))
            }
            Wait::Frame { shot, deadline } => match cx.take_frame_check() {
                Some(fc) => {
                    if let Some(path) = shot {
                        let mut data = Vec::with_capacity(fc.pixels.len() * 4);
                        for p in &fc.pixels {
                            data.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]);
                        }
                        let img = RgbaImage { width: fc.width, height: fc.height, data };
                        if let Some(d) = std::path::Path::new(&path).parent() {
                            let _ = std::fs::create_dir_all(d);
                        }
                        img.save_png(&path)?;
                        println!("wrote {path} ({}x{}, presented buffer)", fc.width, fc.height);
                    } else if fc.mismatches > 0 {
                        bail!(
                            "assert-presented: {} pixels of the presented {}x{} buffer differ from a from-scratch render (first {:?})",
                            fc.mismatches, fc.width, fc.height, fc.first_mismatch
                        );
                    }
                    Ok(None)
                }
                None if now >= deadline => bail!("no frame was presented within the deadline"),
                None => Ok(Some(Wait::Frame { shot, deadline })),
            },
        }
    }

    fn click(&mut self, wb: &mut Workbench, cx: &mut Cx, pos: Point, button: MouseButton, count: u32, mods: Modifiers) {
        self.event(wb, cx, Event::MouseMove { pos, mods });
        self.event(wb, cx, Event::MouseDown { button, pos, click_count: count, mods });
        self.event(wb, cx, Event::MouseUp { button, pos, mods });
    }

    fn step(&mut self, line: &str, wb: &mut Workbench, cx: &mut Cx) -> Result<()> {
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
                    let text = crate::script::key_text(&ks);
                    self.event(wb, cx, Event::ModifiersChanged(ks.mods));
                    self.event(wb, cx, Event::KeyDown { key: ks.key, mods: ks.mods, text, repeat: false });
                    self.event(wb, cx, Event::KeyUp { key: ks.key, mods: ks.mods });
                    self.event(wb, cx, Event::ModifiersChanged(Modifiers::NONE));
                }
            }
            "type" => {
                for ch in unescape(rest).chars() {
                    if ch == '\n' {
                        self.event(wb, cx, Event::KeyDown { key: Key::Enter, mods: Modifiers::NONE, text: None, repeat: false });
                        continue;
                    }
                    let key = if ch == ' ' { Key::Space } else { Key::Char(ch.to_ascii_lowercase()) };
                    let mods = if ch.is_ascii_uppercase() { Modifiers::SHIFT } else { Modifiers::NONE };
                    self.event(wb, cx, Event::KeyDown { key, mods, text: Some(ch.to_string()), repeat: false });
                }
            }
            "text" => self.event(wb, cx, Event::TextInput(unescape(rest))),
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
                for c in 1..count {
                    self.click(wb, cx, Point::new(v[0], v[1]), button, c, mods);
                }
                self.click(wb, cx, Point::new(v[0], v[1]), button, count, mods);
            }
            "move" => {
                let v = nums(2)?;
                self.event(wb, cx, Event::MouseMove { pos: Point::new(v[0], v[1]), mods: Modifiers::NONE });
            }
            "drag" => {
                let v = nums(4)?;
                let (a, b, mods) = (Point::new(v[0], v[1]), Point::new(v[2], v[3]), Modifiers::NONE);
                self.event(wb, cx, Event::MouseMove { pos: a, mods });
                self.event(wb, cx, Event::MouseDown { button: MouseButton::Left, pos: a, click_count: 1, mods });
                for i in 1..=8 {
                    let t = i as f32 / 8.0;
                    let p = Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                    self.event(wb, cx, Event::MouseMove { pos: p, mods });
                }
                self.event(wb, cx, Event::MouseUp { button: MouseButton::Left, pos: b, mods });
            }
            "scroll" => {
                let v = nums(3)?;
                self.event(
                    wb,
                    cx,
                    Event::Scroll { delta: Point::new(0.0, v[2]), pos: Point::new(v[0], v[1]), mods: Modifiers::NONE, precise: true },
                );
            }
            "cmd" => {
                let (id, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                let args: Value = if args.trim().is_empty() { Value::Null } else { serde_json::from_str(args.trim()).context("cmd args must be JSON")? };
                if !wb.run_command(cx, id, &args) {
                    bail!("unknown command {id}");
                }
                self.layout_pass(wb, cx);
            }
            "wait" => {
                let ms: u64 = rest.parse().context("wait <ms>")?;
                self.wait = Some(Wait::Until(Instant::now() + Duration::from_millis(ms)));
            }
            "settle" => self.wait = Some(Wait::Settle { since: Instant::now() }),
            "wait-state" => {
                let rest = rest.trim_start();
                let (ms, rest) = match rest.split_once(char::is_whitespace) {
                    Some((first, tail)) if !first.starts_with('/') => (first.parse::<u64>().context("wait-state [ms] <ptr> <json>")?, tail.trim_start()),
                    _ => (10_000, rest),
                };
                let (ptr, val) = rest.split_once(char::is_whitespace).context("wait-state [ms] <ptr> <json>")?;
                let want: Value = serde_json::from_str(val.trim())?;
                self.wait = Some(Wait::State {
                    what: format!("wait-state {ptr} == {want}"),
                    ptr: ptr.to_string(),
                    op: "==".into(),
                    want,
                    deadline: Instant::now() + Duration::from_millis(ms),
                });
            }
            "wait-for" => {
                let mut it = rest.splitn(4, char::is_whitespace);
                let (Some(ms), Some(ptr), Some(op), Some(val)) = (it.next(), it.next(), it.next(), it.next()) else {
                    bail!("wait-for <ms> <pointer> <op> <json>");
                };
                let want: Value = serde_json::from_str(val.trim())?;
                self.wait = Some(Wait::State {
                    what: format!("wait-for {ptr} {op} {want}"),
                    ptr: ptr.to_string(),
                    op: op.to_string(),
                    want,
                    deadline: Instant::now() + Duration::from_millis(ms.parse().context("wait-for timeout")?),
                });
            }
            "assert-text" | "assert-no-text" => {
                let want = unescape(rest);
                let text = wb.active_doc_view().map(|(d, _)| d.buffer.text()).unwrap_or_default();
                if (op == "assert-text") != text.contains(&want) {
                    bail!("{op} failed for {want:?} in the active editor:\n{text}");
                }
            }
            "assert-state" => {
                let (ptr, val) = rest.split_once(char::is_whitespace).context("assert-state <pointer> <json>")?;
                let want: Value = serde_json::from_str(val.trim())?;
                let got = Self::dump(wb).pointer(ptr).cloned().unwrap_or(Value::Null);
                if got != want {
                    bail!("assert-state {ptr}: expected {want}, got {got}");
                }
            }
            "dump-state" => {
                let s = Self::dump(wb);
                std::fs::write(rest, serde_json::to_string_pretty(&s)?).with_context(|| format!("write {rest}"))?;
            }
            "write-file" => {
                let (p, text) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
                std::fs::write(p, unescape(text)).with_context(|| format!("write {p}"))?;
            }
            "blur" => self.event(wb, cx, Event::Focus(false)),
            "focus" => self.event(wb, cx, Event::Focus(true)),
            "resize" => {
                let v = nums(2)?;
                cx.request_window_size(Size::new(v[0], v[1]));
            }
            "maximize" => cx.set_window_maximized(true),
            "restore" => cx.set_window_maximized(false),
            "shot" => {
                cx.verify_next_frame();
                self.wait = Some(Wait::Frame { shot: Some(rest.to_string()), deadline: Instant::now() + Duration::from_secs(10) });
            }
            "assert-presented" => {
                cx.verify_next_frame();
                self.wait = Some(Wait::Frame { shot: None, deadline: Instant::now() + Duration::from_secs(10) });
            }
            "quit" => self.finish(wb, cx),
            other => bail!("unknown windowed script step `{other}`"),
        }
        Ok(())
    }
}

/// `==`, `!=`, ordering on numbers / lengths, `contains`: the headless `wait-for` operators.
fn cond(got: &Value, op: &str, want: &Value) -> Result<bool> {
    let num = |v: &Value| v.as_f64().or_else(|| v.as_array().map(|a| a.len() as f64)).or_else(|| v.as_str().map(|s| s.len() as f64));
    Ok(match op {
        "==" => got == want,
        "!=" => got != want,
        ">=" | "<=" | ">" | "<" => match (num(got), want.as_f64()) {
            (Some(a), Some(b)) => match op {
                ">=" => a >= b,
                "<=" => a <= b,
                ">" => a > b,
                _ => a < b,
            },
            _ => false,
        },
        "contains" => match (got, want) {
            (Value::String(g), Value::String(w)) => g.contains(w.as_str()),
            (Value::Array(a), w) => {
                a.contains(w) || w.as_str().is_some_and(|w| a.iter().any(|x| x.as_str().map(|x| x.contains(w)).unwrap_or_else(|| x.to_string().contains(w))))
            }
            _ => false,
        },
        other => bail!("unknown operator {other}"),
    })
}
