//! Windowed app shell: adapts the workbench to `ferrum_gfx::AppHandler`.

use crate::workbench::{StartOptions, Workbench};
use ferrum_gfx::{AppHandler, Cx, Event, Scene};
use std::time::Duration;

const TIMER_EXIT: u64 = 999;

pub struct FerrumApp {
    wb: Option<Workbench>,
    start: StartOptions,
    /// Scripted windowed mode (`--script FILE --windowed`).
    script: Option<crate::wscript::WinScript>,
}

impl FerrumApp {
    pub fn new(start: StartOptions) -> FerrumApp {
        FerrumApp { wb: None, start, script: None }
    }

    /// Drive the real window with a script (see `wscript.rs`).
    pub fn with_script(mut self, script: crate::wscript::WinScript) -> FerrumApp {
        self.script = Some(script);
        self
    }
}

impl AppHandler for FerrumApp {
    fn init(&mut self, cx: &mut Cx) {
        let mut wb = Workbench::new(self.start.clone(), cx.waker(), cx);
        wb.size = cx.size();
        if let Some(secs) = std::env::var("FERRUM_EXIT_AFTER").ok().and_then(|s| s.parse::<f64>().ok()) {
            cx.request_timer(Duration::from_secs_f64(secs), TIMER_EXIT);
        }
        log::info!("workbench ready in {:?}", wb.started.elapsed());
        if self.script.is_some() {
            crate::wscript::WinScript::start(cx);
        }
        self.wb = Some(wb);
    }

    fn event(&mut self, ev: Event, cx: &mut Cx) {
        let Some(wb) = self.wb.as_mut() else { return };
        if ev == Event::Timer(crate::wscript::TIMER_SCRIPT) {
            if let Some(s) = self.script.as_mut() {
                s.tick(wb, cx);
            }
            return;
        }
        if ev == Event::Timer(TIMER_EXIT) {
            report_latency(wb);
            wb.quit_unattended(cx); // a timer is nobody's decision about unsaved work
            return;
        }
        if let Event::Resize(s) = ev {
            wb.size = s;
        }
        wb.handle_event(ev, cx);
        if wb.quit_requested {
            report_latency(wb);
        }
    }

    fn paint(&mut self, scene: &mut Scene, cx: &mut Cx) {
        if let Some(wb) = self.wb.as_mut() {
            wb.size = scene.size();
            wb.redraws += 1; // a real frame (the windowed counterpart of the headless count)
            wb.paint(scene, cx);
        }
    }
}

/// Log typing latency (key delivery -> end of the paint showing it).
pub fn report_latency(wb: &Workbench) {
    let mut v: Vec<f64> = wb.latency_samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    if v.is_empty() {
        return;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    let msg = format!(
        "key->paint latency over {} keys: median {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        v.len(),
        p(0.5),
        p(0.95),
        v[v.len() - 1]
    );
    log::info!("{msg}");
    if std::env::var_os("FERRUM_LOG_STARTUP").is_some() {
        eprintln!("ferrum: {msg}");
    }
}
