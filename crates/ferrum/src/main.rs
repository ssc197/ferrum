//! Ferrum: a native code editor with VS Code's UX.
//!
//! `ferrum [paths...]` opens a window. `ferrum --screenshot out.png [--size WxH]
//! [--scale S] [--script file] [--no-render] [paths...]` runs headlessly (see `script.rs`).
//!
//! Windows release builds use the GUI subsystem (no console window when started from
//! Explorer); output of `--script` / `--screenshot` / `--help` runs still reaches the
//! terminal they were started from (`attach_parent_console`).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use ferrum::{app, applog, script, theme, workbench};

use ferrum_gfx::{Color, Size, WindowConfig};
use std::path::PathBuf;
use workbench::StartOptions;

fn usage() -> ! {
    eprintln!(
        "usage: ferrum [--screenshot OUT.png] [--size WxH] [--scale S] [--script FILE] [--no-render] [--new-window] [--agent | --ide] [PATH[:LINE[:COL]]...]\n       ferrum --join <link> | --open-url <ferrum://collab/join?...>\n       ferrum --remote wsl+<distro> | ssh-remote+<host> | attached-container+<hex> [/linux/path]\n       ferrum --folder-uri vscode-remote://<authority>/linux/path"
    );
    std::process::exit(2);
}

/// `ferrum --help`: the flags a person uses (the scripted test mode is described in `script.rs`).
const HELP: &str = "ferrum: a native code editor.

usage: ferrum [options] [PATH[:LINE[:COL]]...]

options:
  -n, --new-window       open an empty window (no folder restored)
      --agent | --ide    start this window in Agent mode or in the IDE (the setting is not changed)
      --join <link>      join a collaboration session (a ferrum://collab/join?... link, or - for stdin)
      --open-url <url>   handle a ferrum://collab/join?... link
      --remote <target>  open a remote folder: wsl+<distro> | ssh-remote+<host> | attached-container+<hex> [/linux/path]
      --folder-uri <uri> open vscode-remote://<authority>/linux/path
  -V, --version          print the version and exit
  -h, --help             print this help and exit";

/// `--version` / `--help` (anywhere before a `--`): print and exit 0 before anything is read,
/// written or opened (no window, no configuration, no display needed).
fn info_flag(argv: &[std::ffi::OsString]) -> Option<String> {
    for a in argv.iter().skip(1) {
        match a.to_str() {
            Some("--") => return None,
            Some("-V") | Some("--version") => return Some(format!("ferrum {}", env!("CARGO_PKG_VERSION"))),
            Some("-h") | Some("--help") => return Some(HELP.to_string()),
            _ => {}
        }
    }
    None
}

fn main() {
    // `<exe> --ferrum-ptywatch <pid>`: a terminal's die_with_parent watcher (`ferrum_term`);
    // before anything else runs. Returns at once otherwise.
    ferrum_term::ptywatch_main_if_requested();
    // `ferrum --ferrum-agent-reaper <agent> <args>...`: the small supervisor every agent is
    // started through (Linux; `ferrum_agent::transport` module docs). Nothing else runs.
    {
        let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
        if argv.get(1).is_some_and(|a| a == ferrum_agent::transport::REAPER_ARG) {
            ferrum_agent::transport::reaper_main(&argv[2..]);
        }
        // A Ferrum started from an agent's shell inherited that chat's Vault address:
        // it goes from this process's environment before any thread
        // starts and before anything is spawned, so no terminal, task, LSP server, git, dialog
        // or agent of this Ferrum gets it (Ferrum gives a chat's agent its own address). Not
        // before the agent reaper above: the reaper is the supervisor of one agent process
        // Ferrum started, and passes on the environment Ferrum gave it (that agent's own
        // address); it never returns.
        // Started from a Vault terminal it inherited that terminal's address the same way, and the
        // user's own variables that hold it: they go too.
        // SAFETY: single-threaded here (no thread has been started: the argument vector above
        // is all that ran), so nothing reads the environment concurrently.
        unsafe {
            for name in ferrum::vault::terminals::inherited(std::env::vars_os()) {
                std::env::remove_var(name);
            }
        }
        // macOS: started from Finder / the Dock, the PATH is launchd's, without the folders
        // the user's shell adds (`~/.local/bin`, Homebrew): take the login shell's, so agents
        // (Claude Code, Codex), language servers and tools are found as in the terminal.
        // SAFETY: still single-threaded, as above.
        #[cfg(target_os = "macos")]
        unsafe {
            ferrum_platform::login_path::adopt()
        };
        // `ferrum --run-routine <id>`: run one routine headlessly and exit (the OS scheduler
        // and the window start it; `ferrum::routines::headless`).
        if argv.get(1).is_some_and(|a| a == ferrum::routines::headless::ARG) {
            #[cfg(windows)]
            ferrum_platform::console::attach_parent_console();
            applog::init(true);
            // user settings only; no window and no feature object exists here
            if !ferrum::features::Features::from_user(&ferrum_workspace::Settings::load_default(None)).on(ferrum::features::Feature::Agents) {
                // (On Windows, with no console, this warning goes nowhere: Ferrum keeps no log file;
                // the exit code is the only trace. Under systemd it reaches the user journal.)
                log::warn!("--run-routine was refused: {}", ferrum::features::Feature::Agents.off_text());
                eprintln!("ferrum: {}", ferrum::features::Feature::Agents.off_text());
                std::process::exit(2);
            }
            let args: Vec<String> = argv[2..].iter().map(|a| a.to_string_lossy().into_owned()).collect();
            std::process::exit(ferrum::routines::headless::main(&args));
        }
    }
    {
        let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
        if let Some(text) = info_flag(&argv) {
            #[cfg(windows)]
            ferrum_platform::console::attach_parent_console();
            println!("{text}");
            std::process::exit(0);
        }
    }
    let started = std::time::Instant::now();
    // A file-size limit (`ulimit -f`) must surface as EFBIG (a journal write error the user
    // is told about), never as SIGXFSZ killing the editor.
    ferrum_platform::private::ignore_sigxfsz();
    // SIGTERM / SIGINT / SIGHUP quit through the workbench (journals kept), not by the default action.
    ferrum_platform::signals::request();
    #[cfg(windows)]
    ferrum_platform::console::attach_parent_console();
    let mut screenshot: Option<PathBuf> = None;
    let mut script: Option<PathBuf> = None;
    let mut size: Option<Size> = None;
    let mut scale = 1.0f32;
    let mut no_render = false;
    let mut windowed = std::env::var_os("FERRUM_SCRIPT_WINDOWED").is_some_and(|v| v != "0");
    let mut paths = Vec::new();
    // `--new-window` (File > New Window): an empty window, no folder restored.
    let mut new_window = false;
    // `--agent` / `--ide`: this window's mode; the setting is not written.
    let mut mode: Option<ferrum::agent_mode::WindowMode> = None;
    let mut set_mode = |m: ferrum::agent_mode::WindowMode| {
        if mode.is_some_and(|x| x != m) {
            eprintln!("ferrum: --agent and --ide cannot be used together");
            usage();
        }
        mode = Some(m);
    };
    // `--join <link>`: join a collaboration session.
    let mut join: Option<String> = None;
    // `--remote wsl+<distro> <linux path>` (the `ferrum .` launcher inside WSL) and
    // `--folder-uri vscode-remote://wsl+<distro>/<path>`.
    // `--open-url <ferrum://...>` (the URL handler the installers register):
    // validated strictly; a command line that carries a URL anywhere else is ignored whole.
    let (open_url_raw, raw) = ferrum::collab::url::split_url_arg(std::env::args().skip(1).collect());
    let (remote, rest) = match ferrum::host::launch::take_remote_args(raw) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("ferrum: {e}");
            usage();
        }
    };
    let mut args = rest.into_iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screenshot" => screenshot = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--script" => script = Some(args.next().map(PathBuf::from).unwrap_or_else(|| usage())),
            "--size" => {
                let s = args.next().unwrap_or_else(|| usage());
                let (w, h) = s.split_once('x').unwrap_or_else(|| usage());
                match (w.parse::<f32>(), h.parse::<f32>()) {
                    (Ok(w), Ok(h)) if w >= 200.0 && h >= 150.0 => size = Some(Size::new(w, h)),
                    _ => usage(),
                }
            }
            "--scale" => {
                scale = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .filter(|s: &f32| *s > 0.2 && *s <= 4.0)
                    .unwrap_or_else(|| usage())
            }
            "--no-render" => no_render = true,
            "--windowed" => windowed = true,
            "-n" | "--new-window" => new_window = true,
            "--agent" => set_mode(ferrum::agent_mode::WindowMode::Agent),
            "--ide" => set_mode(ferrum::agent_mode::WindowMode::Ide),
            "--join" => join = ferrum::collab::url::join_value(args.next().unwrap_or_else(|| usage()), std::io::stdin()),
            "--" => paths.extend(args.by_ref()),
            _ => paths.push(a),
        }
    }
    if mode == Some(ferrum::agent_mode::WindowMode::Agent) && join.is_some() {
        eprintln!("ferrum: --agent cannot join a collaboration session");
        usage();
    }
    // `--script FILE --windowed`: the script drives a REAL window (see `wscript.rs`).
    let windowed_script = windowed && script.is_some() && screenshot.is_none();
    let headless = !windowed_script && (screenshot.is_some() || script.is_some() || no_render);
    // A real window needs a display and the window libraries (loaded at run time); say so in one
    // line and exit, before anything is read or written (the dependency would panic instead).
    if !headless && let Err(line) = ferrum_platform::display::preflight() {
        eprintln!("ferrum: {line}");
        std::process::exit(1);
    }
    // A test host (a server started directly, no wsl.exe) exists only in scripted test mode.
    if remote.as_ref().is_some_and(|r| matches!(r.authority, ferrum::host::Authority::Test(_))) && script.is_none() {
        eprintln!("ferrum: test+ remotes are only available with --script");
        usage();
    }
    // Fixes whether the test-only component list override is honoured (scripted test mode only).
    ferrum::components::init(script.is_some());
    // Removals that could not be done at the last run (a loaded library cannot be deleted on Windows).
    ferrum::components::start_pending_removal();
    // Before `ferrum_gfx::run` and `script::run`: a loader set after the first font load has no effect.
    ferrum::components::font::install_loader();
    // Before any document is opened: the grammars' source (a no-op when they are in the binary).
    ferrum::components::grammars::install_source();
    applog::init(true);
    log::info!("ferrum {} starting", env!("CARGO_PKG_VERSION"));
    let feats = ferrum::features::at_process_start();
    // A flag that names a switched-off feature: a terminal or the OS scheduler sees the code.
    if let Some(why) = ferrum::features::refuse_cli(feats, &ferrum::features::CliFlags { join: join.is_some(), remote: remote.is_some() }) {
        // Never any part of the link or the invite: the text is the feature's own.
        let flag = if join.is_some() && !feats.on(ferrum::features::Feature::Collaboration) { "--join" } else { "--remote" };
        log::warn!("{flag} was refused: {why}");
        eprintln!("ferrum: {why}");
        std::process::exit(2);
    }
    // `--agent` with Agents off is not an exit (a shortcut that does nothing looks broken): the
    // window opens as the IDE and says so.
    let agents_off_notice = ferrum::features::agent_flag_notice(feats, mode == Some(ferrum::agent_mode::WindowMode::Agent));
    // With Collaboration off the link is not parsed and not kept: only "which feature" is known.
    let open_url = open_url_raw.map(|u| u.examine(feats.on(ferrum::features::Feature::Collaboration)));
    if headless {
        let opts = script::ScriptOptions {
            screenshot,
            size: size.unwrap_or(Size::new(1280.0, 800.0)),
            scale,
            script,
            render: !no_render,
        };
        let start = StartOptions {
            paths,
            headless: true,
            size: Some(opts.size),
            restore_last: false,
            // Test-only commands exist only in scripted test mode.
            test_mode: opts.script.is_some(),
            remote: remote.clone(),
            join: join.clone(),
            open_url: open_url.clone(),
            unattended: true,
            model: None,
            mode,
            agents_off_notice,
        };
        let code = match script::run(opts, start) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("ferrum: {e:#}");
                2
            }
        };
        std::process::exit(code);
    }
    let store = ferrum_workspace::StateStore::load_default();
    let win = store.state.window.clone().unwrap_or_default();
    let size = size.unwrap_or(Size::new(win.width.max(400) as f32, win.height.max(300) as f32));
    // The one read of the user's settings before the window exists: the theme and the renderer.
    let user_settings = ferrum_workspace::Settings::load_default(None);
    let theme0 = theme::load_theme(&user_settings.color_theme());
    let bg = theme0.color("editor.background").map(Color::from_u8).unwrap_or(Color::rgb(0x1e1e1e));
    let dark = theme::UiTheme::new(theme0).dark;
    let config = WindowConfig {
        title: "Ferrum".into(),
        size,
        background: bg,
        maximized: win.maximized,
        dark_decorations: Some(dark),
        backend: ferrum::renderer::configured(&user_settings),
        // The full mark; 64 px is what X11 and Windows scale from.
        // Windows taskbar / Alt-Tab: the exe's own multi-size icon (ordinal 1 in ferrum.rc),
        // else a 256 px rasterization (debug builds without rc.exe).
        icon_resource: Some(1),
        taskbar_icon: if cfg!(windows) {
            Some((256, 256, ferrum::brand::rasterize(ferrum::brand::Mark::Full, 256)))
        } else {
            None
        },
        icon: Some((64, 64, ferrum::brand::rasterize(ferrum::brand::Mark::Full, 64))),
        ..Default::default()
    };
    let start = StartOptions {
        paths,
        headless: false,
        size: None,
        restore_last: !windowed_script && !new_window && join.is_none() && open_url.is_none(),
        // Test-only commands exist only in scripted test mode.
        test_mode: windowed_script,
        remote,
        join,
        open_url,
        // A windowed script or a timed exit is not a user at a window (crash recovery).
        unattended: windowed_script || std::env::var_os("FERRUM_EXIT_AFTER").is_some(),
        model: None,
        mode,
        agents_off_notice,
    };
    log::info!("pre-window setup {:?}", started.elapsed());
    let mut app = app::FerrumApp::new(start);
    if windowed_script && let Some(p) = &script {
        match ferrum::wscript::WinScript::load(p) {
            Ok(s) => app = app.with_script(s),
            Err(e) => {
                eprintln!("ferrum: {e:#}");
                std::process::exit(2);
            }
        }
    }
    if let Err(e) = ferrum_gfx::run(config, app) {
        eprintln!("ferrum: {e:#}");
        std::process::exit(1);
    }
    if windowed_script {
        std::process::exit(ferrum::wscript::exit_code());
    }
}
