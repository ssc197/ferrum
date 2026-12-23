//! Attaching context beyond `@`: files and folders dragged from
//! Ferrum's Explorer or dropped from the system's file manager onto the chat, images pasted
//! from the clipboard or dropped as files; the policy (secrets refused, outside the folder
//! marked), the image size cap, the payload the fake `claude` / fake `codex` received, the
//! WSL path translation (also through `ferrum-server` as `agent_remote::attach_suite`).

mod fake_program;
#[path = "agent_env/mod.rs"]
mod agent_env;

use agent_env::*;
use serde_json::{Value, json};
use std::path::Path;

const FAKE_CLAUDE: &str = env!("CARGO_BIN_EXE_ferrum-fake-claude");
const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_ferrum-fake-codex");
const OPEN_CLAUDE: &str = "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/claude-code == \"ready\"\n";

fn claude_env() -> Env {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), "{}").unwrap();
    std::fs::write(e.ws.join("a.txt"), "alpha\n").unwrap();
    std::fs::write(e.ws.join("b.txt"), "beta\n").unwrap();
    std::fs::create_dir_all(e.ws.join("src")).unwrap();
    std::fs::write(e.ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(e.ws.join(".env"), "TOKEN=x\n").unwrap();
    e
}

/// A small PNG (a red square).
fn png(path: &Path) -> Vec<u8> {
    let bytes = ferrum_gfx::clipimage::encode_png(4, 4, &[255, 0, 0, 255].repeat(16)).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

fn user_messages(e: &Env) -> Vec<Value> {
    std::fs::read_to_string(e.root.join("bin/claude.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v.get("in").cloned())
        .filter(|v| v["type"] == "user")
        .collect()
}

fn ok(e: &Env, s: &str) {
    let (code, out) = run(e, s, &[&p(&e.ws)]);
    assert_eq!(code, 0, "{out}");
}

fn view(st: &Value) -> &Value {
    &st["agent"]["view"]
}

fn center(r: &Value) -> (f64, f64) {
    (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0)
}

const SUBMIT: &str = "cmd workbench.action.chat.submit {\"text\": \"look\"}\nwait-for 20000 /agent/conns/0/turns/0/running == false\n";

#[test]
fn files_dropped_from_the_system_on_the_chat_are_attached_by_the_rules() {
    let e = claude_env();
    let outside = e.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("notes.txt"), "n\n").unwrap();
    let img = png(&e.ws.join("shot.png"));
    // where the chat is (headless layout is fixed for a run size)
    ok(&e, &format!("{OPEN_CLAUDE}{}", dump(&e, "layout.json")));
    let (x, y) = center(&state(&e, "layout.json")["rects"]["aux"]);
    let s = format!(
        "{OPEN_CLAUDE}move {x} {y}\ndrop {} {} {} {} {}\nsettle\n{}{SUBMIT}{}",
        e.ws.join("a.txt").display(),
        e.ws.join("src").display(),
        outside.join("notes.txt").display(),
        e.ws.join(".env").display(),
        e.ws.join("shot.png").display(),
        dump(&e, "dropped.json"),
        dump(&e, "sent.json")
    );
    ok(&e, &s);
    let d = state(&e, "dropped.json");
    let kinds = view(&d)["attachmentKinds"].as_array().unwrap().clone();
    let labels: Vec<&str> = kinds.iter().map(|k| k["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["a.txt", "src/", "notes.txt", "shot.png"], "{kinds:?}");
    assert_eq!(kinds[1]["dir"], true);
    assert_eq!(kinds[2]["outside"], true, "outside the folder: attached, marked");
    assert_eq!(kinds[0]["outside"], false);
    assert_eq!(kinds[3]["image"]["mime"], "image/png");
    assert_eq!(kinds[3]["image"]["thumb"], json!([4, 4]), "a thumbnail");
    assert!(d["agent"]["extras"].to_string().contains(".env was not attached: it looks like it holds secrets"), "{}", d["agent"]["extras"]);
    assert!(d["tabs"].to_string().matches("a.txt").count() == 0, "a drop on the chat opens nothing: {}", d["tabs"]);
    // what Claude Code received
    let m = user_messages(&e);
    let content = m[0]["message"]["content"].as_array().unwrap();
    let all = serde_json::to_string(content).unwrap();
    assert!(all.contains(&format!("@{}", e.ws.join("a.txt").display())), "a.txt as a reference, like @ (not open in an editor): {all}");
    assert!(all.contains(&format!("@{}", e.ws.join("src").display())), "the folder as a reference: {all}");
    assert!(all.contains(&format!("@{}", outside.join("notes.txt").display())) || all.contains("notes.txt"), "{all}");
    let image = content.iter().find(|b| b["type"] == "image").unwrap_or_else(|| panic!("{all}"));
    assert_eq!(image["source"]["media_type"], "image/png");
    assert_eq!(image["source"]["data"].as_str().unwrap().len(), img.len().div_ceil(3) * 4);
    assert!(!all.contains("TOKEN"), "the secret file was not sent");
    assert_eq!(view(&state(&e, "sent.json"))["attachments"], json!([]));
}

#[test]
fn a_drop_elsewhere_still_opens_the_file() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}move 600 300\ndrop {}\nsettle\n{}", e.ws.join("a.txt").display(), dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    assert_eq!(view(&d)["attachments"], json!([]));
    assert!(d["active"].to_string().contains("a.txt"), "{}", d["active"]);
}

#[test]
fn files_dragged_from_the_explorer_onto_the_chat_are_attached() {
    let e = claude_env();
    ok(&e, &format!("{OPEN_CLAUDE}{}", dump(&e, "layout.json")));
    let l = state(&e, "layout.json");
    let ex = l["sidebarViews"].as_array().unwrap().iter().find(|v| v["id"] == "workbench.view.explorer").unwrap()["state"].clone();
    let rows = &ex["rowsRect"];
    let rh = ex["rowH"].as_f64().unwrap();
    let rx = rows[0].as_f64().unwrap() + 40.0;
    let row = |i: f64| rows[1].as_f64().unwrap() + rh * i + rh / 2.0;
    let (ax, ay) = center(&l["rects"]["aux"]);
    // rows: src/ (folders first; the press expands it), then its main.rs
    let drag = |i: f64, name: &str| format!("mousedown {rx} {}\nmousemove {} {}\nmousemove {ax} {ay}\n{}mouseup {ax} {ay}\nsettle\n", row(i), rx + 20.0, row(i), dump(&e, name));
    let s = format!("{OPEN_CLAUDE}{}{}{}{SUBMIT}", drag(0.0, "over1.json"), drag(1.0, "over2.json"), dump(&e, "end.json"));
    ok(&e, &s);
    assert_eq!(view(&state(&e, "over1.json"))["dropHover"], true, "the drop target shows while dragging over the chat");
    let end = state(&e, "end.json");
    let kinds = view(&end)["attachmentKinds"].as_array().unwrap().clone();
    let labels: Vec<&str> = kinds.iter().map(|k| k["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["src/", "main.rs"], "{kinds:?}");
    assert_eq!(view(&end)["dropHover"], false);
    let all = serde_json::to_string(&user_messages(&e)[0]["message"]["content"]).unwrap();
    assert!(all.contains(&format!("@{}", e.ws.join("src").display())) && all.contains(&format!("@{}", e.ws.join("src/main.rs").display())), "{all}");
}

#[test]
fn a_pasted_image_is_attached_and_sent_and_the_size_is_capped() {
    let e = claude_env();
    let img = png(&e.root.join("clip.png"));
    std::fs::write(e.root.join("big.png"), vec![0u8; 5 * 1024 * 1024 + 1]).unwrap();
    let s = format!(
        "{OPEN_CLAUDE}clipboard-image {}\nkey ctrl+v\nsettle\n{}clipboard-image {}\nkey ctrl+v\nsettle\n{}clipboard-image none\n{SUBMIT}",
        e.root.join("clip.png").display(),
        dump(&e, "pasted.json"),
        e.root.join("big.png").display(),
        dump(&e, "big.json")
    );
    ok(&e, &s);
    let p = state(&e, "pasted.json");
    assert_eq!(view(&p)["attachments"], json!(["Pasted image 1.png"]));
    assert_eq!(view(&p)["input"], "", "no text was pasted");
    let b = state(&e, "big.json");
    assert_eq!(view(&b)["attachments"], json!(["Pasted image 1.png"]), "the big one was not attached");
    assert!(b["agent"]["extras"].to_string().contains("at most 5.0 MB"), "{}", b["agent"]["extras"]);
    let content = user_messages(&e)[0]["message"]["content"].clone();
    let image = content.as_array().unwrap().iter().find(|b| b["type"] == "image").cloned().unwrap();
    assert_eq!(image["source"]["data"].as_str().unwrap().len(), img.len().div_ceil(3) * 4);
    // never written into the folder
    let names: Vec<String> = std::fs::read_dir(&e.ws).unwrap().flatten().map(|d| d.file_name().to_string_lossy().into_owned()).collect();
    assert!(!names.iter().any(|n| n.contains("Pasted") || n.ends_with(".png")), "{names:?}");
}

#[test]
fn codex_gets_an_image_as_a_data_url() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "codex"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CODEX, bin.join("codex")).unwrap();
    std::fs::write(bin.join("codex.json"), json!({"log": true, "turns": [[{"text": "seen"}]]}).to_string()).unwrap();
    png(&e.root.join("clip.png"));
    let s = format!(
        "cmd workbench.action.chat.open\nwait-for 15000 /agent/availKind/codex == \"ready\"\nclipboard-image {}\nkey ctrl+v\nclipboard-image none\ncmd workbench.action.chat.submit {{\"text\": \"look\"}}\n{}",
        e.root.join("clip.png").display(),
        turn_done(0)
    );
    ok(&e, &s);
    let log = std::fs::read_to_string(bin.join("codex.log")).unwrap();
    let start: Value = log.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()).find(|v| v["method"] == "turn/start").unwrap();
    let input = start["params"]["input"].as_array().unwrap();
    let img = input.iter().find(|i| i["type"] == "image").unwrap_or_else(|| panic!("{input:?}"));
    assert!(img["url"].as_str().unwrap().starts_with("data:image/png;base64,iVBOR"), "{img}");
}

/// A WSL window: a `\\wsl.localhost\<distro>\…` path becomes the distribution's path;
/// another Windows path is a file the agent cannot see (refused with a message). Locally the
/// same strings are no paths of this machine and are refused or attached as given.
#[test]
fn wsl_paths_dropped_on_the_chat() {
    let e = claude_env();
    ok(&e, &format!("{OPEN_CLAUDE}{}", dump(&e, "layout.json")));
    let (x, y) = center(&state(&e, "layout.json")["rects"]["aux"]);
    let unc = format!("\\\\wsl.localhost\\Ubuntu{}", e.ws.join("a.txt").display().to_string().replace('/', "\\"));
    let s = format!("{OPEN_CLAUDE}move {x} {y}\ndrop {unc} C:\\Users\\me\\notes.docx\nsettle\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    if remote() {
        let kinds = view(&d)["attachmentKinds"].as_array().unwrap().clone();
        assert_eq!(kinds.len(), 1, "{kinds:?}");
        assert_eq!(kinds[0]["path"], e.ws.join("a.txt").display().to_string(), "translated to the distribution's path");
        assert_eq!(kinds[0]["outside"], false);
        assert!(d["agent"]["extras"].to_string().contains("the agent runs in Ubuntu and cannot see C:"), "{}", d["agent"]["extras"]);
    } else {
        assert!(!view(&d)["attachmentKinds"].to_string().contains("wsl.localhost") || view(&d)["attachmentKinds"].to_string().contains("outside"), "{}", view(&d));
    }
}

/// A link in the folder to a secret is judged by what it points to, also in a WSL
/// window (the server's facts of the path: its real location), never by its name alone.
#[cfg(unix)]
#[test]
fn a_link_to_a_secret_is_not_attached_locally_or_on_the_remote_host() {
    let e = claude_env();
    let outside = e.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("id_rsa"), "-----BEGIN OPENSSH PRIVATE KEY-----\n").unwrap();
    std::os::unix::fs::symlink(outside.join("id_rsa"), e.ws.join("notes.txt")).unwrap();
    ok(&e, &format!("{OPEN_CLAUDE}{}", dump(&e, "layout.json")));
    let (x, y) = center(&state(&e, "layout.json")["rects"]["aux"]);
    let link = e.ws.join("notes.txt").display().to_string();
    // a remote window may attach it before the server reported the path: it is judged again
    // before the message is sent
    let s = format!("{OPEN_CLAUDE}move {x} {y}\ndrop {link}\nsettle\nwait 500\nsettle\ncmd workbench.action.chat.submit {{\"text\": \"look\"}}\n{}{}", turn_done(0), dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    let sent = serde_json::to_string(&user_messages(&e)).unwrap();
    assert!(!sent.contains("notes.txt") && !sent.contains("id_rsa"), "the link to a secret was sent: {sent}");
    let extras = d["agent"]["extras"].to_string();
    assert!(extras.contains("was not attached") || extras.contains("was not sent"), "{extras}");
}

/// Screenshot (run manually): chips with a thumbnail and an outside-the-folder file.
#[test]
#[ignore]
fn screenshot_chips() {
    let dir = std::path::PathBuf::from(std::env::var("FERRUM_SHOTS").unwrap_or_else(|_| "/tmp/ferrum-agent-shots".into()));
    std::fs::create_dir_all(&dir).unwrap();
    let e = claude_env();
    let outside = e.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("notes.txt"), "n\n").unwrap();
    // a larger picture for the thumbnail
    let mut px = Vec::new();
    for y in 0..120u32 {
        for x in 0..160u32 {
            px.extend([(x * 255 / 160) as u8, (y * 255 / 120) as u8, 180, 255]);
        }
    }
    std::fs::write(e.root.join("clip.png"), ferrum_gfx::clipimage::encode_png(160, 120, &px).unwrap()).unwrap();
    let s = format!(
        "{OPEN_CLAUDE}move 1230 400\ndrop {} {} {}\nclipboard-image {}\nkey ctrl+v\nclipboard-image none\nwait 400\nshot {}\n",
        e.ws.join("a.txt").display(),
        e.ws.join("src").display(),
        outside.join("notes.txt").display(),
        e.root.join("clip.png").display(),
        dir.join("attach-chips.png").display()
    );
    let script_path = e.root.join("shots.txt");
    std::fs::write(&script_path, s).unwrap();
    let o = std::process::Command::new(env!("CARGO_BIN_EXE_ferrum"))
        .args(["--size", "1400x860", "--script"])
        .arg(&script_path)
        .arg(&e.ws)
        .env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn")
        .env("PATH", format!("{}:/usr/bin:/bin", e.root.join("bin").display()))
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

// A local folder's `@` list is now a popup at the input (`/agent/view/at`),
// not the centred Quick Pick; a remote window keeps the Quick Pick. These two tests run in
// both worlds, so the path they wait on and read the rows from depends on `remote()`.
// A remote window's `@` is the same popup (the server lists the folder), so
// both worlds read the popup.
fn rows_path() -> &'static str {
    "/agent/view/at/items"
}

fn rows(st: &Value) -> Value {
    at(st)["items"].clone()
}

/// `@` as the keyboard sends it (a key press that carries text; the text-input event is only
/// the IME's) opens the list of the project's files AND folders at once, with nothing typed
/// after it; it is the mention key only at the start of the input or after a space; Esc
/// closes the list and leaves the `@` as typed text. (It used to do nothing at all: the
/// trigger only watched the IME's text event.)
#[test]
fn typing_at_in_the_chat_opens_the_list_of_files_and_folders() {
    let e = claude_env();
    // a folder Git refuses (broken repository): the list does not depend on Git
    std::fs::create_dir_all(e.ws.join(".git")).unwrap();
    std::fs::write(e.ws.join(".git/HEAD"), "garbage\n").unwrap();
    std::fs::write(e.ws.join(".gitignore"), "ignored/\n").unwrap();
    std::fs::create_dir_all(e.ws.join("ignored")).unwrap();
    std::fs::write(e.ws.join("ignored/hidden.txt"), "x\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 15000 {} contains \"a.txt\"\n{}key escape\nsettle\n{}type foo@\nsettle\n{}",
        rows_path(),
        dump(&e, "at.json"),
        dump(&e, "esc.json"),
        dump(&e, "mid.json")
    );
    ok(&e, &s);
    let a = state(&e, "at.json");
    let items = rows(&a).to_string();
    assert!(items.contains("a.txt") && items.contains("src/"), "files and folders: {items}");
    assert!(!items.contains("hidden.txt") && !items.contains("ignored/"), "ignore rules are honoured: {items}");
    assert_eq!(view(&a)["input"], "@", "the typed @ stays until something is picked");
    let x = state(&e, "esc.json");
    assert_eq!(view(&x)["input"], "@", "Esc leaves the @ as typed text");
    assert!(x["quickInput"].is_null(), "{}", x["quickInput"]);
    let m = state(&e, "mid.json");
    assert_eq!(view(&m)["input"], "@foo@", "an @ inside a word is plain text");
    assert!(m["quickInput"].is_null(), "{}", m["quickInput"]);
}

/// The list narrows as you type after `@` (the name, else the path); a folder can be picked
/// (it is attached as a folder reference) as well as a file; the `@` leaves the input.
#[test]
fn the_at_list_narrows_and_a_folder_can_be_picked() {
    let e = claude_env();
    std::fs::create_dir_all(e.ws.join("docs/deep")).unwrap();
    std::fs::write(e.ws.join("docs/deep/zebra.md"), "z\n").unwrap();
    let rp = rows_path();
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 15000 {rp} contains \"docs/\"\ntype deep\nwait-for 15000 {rp}/0 == \"deep/\"\n{}key enter\nsettle\n{}type @zeb\nwait-for 15000 {rp}/0 == \"zebra.md\"\n{}key enter\nsettle\n{}",
        dump(&e, "narrow.json"),
        dump(&e, "folder.json"),
        dump(&e, "zeb.json"),
        dump(&e, "file.json")
    );
    ok(&e, &s);
    let n = state(&e, "narrow.json");
    // The popup also matches the path ("deep" is in docs/deep/zebra.md), so the folder
    // is the first row, not the only one
    assert_eq!(rows(&n)[0], "deep/", "{}", rows(&n));
    let f = state(&e, "folder.json");
    let kinds = view(&f)["attachmentKinds"].as_array().unwrap().clone();
    assert_eq!(kinds.len(), 1, "{kinds:?}");
    assert_eq!(kinds[0]["dir"], true, "a folder reference: {kinds:?}");
    assert_eq!(kinds[0]["label"], "deep/");
    assert_eq!(view(&f)["input"], "", "the @ was taken out");
    let z = state(&e, "file.json");
    assert_eq!(view(&z)["attachments"], json!(["deep/", "zebra.md"]), "{}", view(&z));
}

/// A folder with nothing in it: the list opens and says so.
#[test]
fn the_at_list_of_an_empty_folder_says_so() {
    let e = env_with(true, "generic", json!([]), json!({"ferrum.agent.defaultAgent": "claude-code"}));
    let bin = e.root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    fake_program::install(FAKE_CLAUDE, bin.join("claude")).unwrap();
    std::fs::write(bin.join("claude.json"), "{}").unwrap();
    for d in std::fs::read_dir(&e.ws).unwrap().flatten() {
        let _ = std::fs::remove_file(d.path());
    }
    let mp = "/agent/view/at/message";
    let s = format!("{OPEN_CLAUDE}type @\nwait-for 15000 {mp} == \"No files found in this folder\"\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    assert_eq!(rows(&state(&e, "d.json")), json!([]));
}

/// The plus icon opens the system's file dialog (not the in-app list): several files, starting
/// in the project folder; each chosen file is attached by the drop rules (a secret is refused
/// with its reason). In a WSL window the dialog starts at the distribution's UNC path and the
/// chosen Windows paths are mapped back to Linux paths; a file outside that distribution is
/// refused with a sentence. Cancelling attaches nothing.
#[test]
fn the_plus_icon_opens_the_system_file_dialog_and_attaches_the_chosen_files() {
    let e = claude_env();
    let unc = |p: &Path| format!("\\\\wsl.localhost\\Ubuntu{}", p.display().to_string().replace('/', "\\"));
    let (a, b, env) = (e.ws.join("a.txt"), e.ws.join("b.txt"), e.ws.join(".env"));
    let (a, b, env) = if remote() { (unc(&a), unc(&b), unc(&env)) } else { (a.display().to_string(), b.display().to_string(), env.display().to_string()) };
    let other = "\\\\server\\share\\x.txt";
    // A Windows file chosen in a WSL window follows the rule of a drop (the
    // stricter one): a small text file's content is attached, anything else is refused; the plus
    // icon no longer makes a `/mnt/c/...` reference of it
    let windows = "C:\\Users\\me\\n.txt";
    let s = format!(
        "{OPEN_CLAUDE}click-at /chat/composer/chips/0/rect\nwait-for 5000 /dialog/open == true\n{}dialog cancel\nsettle\n{}click-at /chat/composer/chips/0/rect\nwait-for 5000 /dialog/open == true\ndialog pick {a} {b} {env} {other} {windows}\nsettle\n{}",
        dump(&e, "open.json"),
        dump(&e, "cancelled.json"),
        dump(&e, "done.json")
    );
    ok(&e, &s);
    let o = state(&e, "open.json");
    assert!(o["quickInput"].is_null() || o["quickInput"]["items"].is_null(), "no in-app list: {}", o["quickInput"]);
    assert_eq!(o["dialog"]["request"]["kind"], "files", "{}", o["dialog"]);
    let start = o["dialog"]["request"]["startDir"].as_str().unwrap();
    if remote() {
        assert_eq!(start, unc(&e.ws), "the distribution's UNC path of the folder");
    } else {
        assert_eq!(start, e.ws.display().to_string(), "the project folder");
    }
    assert_eq!(view(&state(&e, "cancelled.json"))["attachments"], json!([]));
    let d = state(&e, "done.json");
    assert_eq!(view(&d)["attachments"], json!(["a.txt", "b.txt"]), "{}", view(&d));
    let extras = d["agent"]["extras"].to_string();
    assert!(extras.contains(".env was not attached: it looks like it holds secrets"), "{extras}");
    if remote() {
        // The drop rule's sentence (it was "it is not a file of ...")
        assert!(extras.contains("x.txt was not attached: the agent runs in"), "{extras}");
        assert!(extras.contains("n.txt was not attached: the agent runs in"), "{extras}");
        assert!(!view(&d)["attachmentKinds"].to_string().contains("/mnt/c"), "no /mnt/c reference: {}", view(&d)["attachmentKinds"]);
    }
}

/// Where the dialog is unavailable the plus icon shows the in-app list instead.
#[test]
fn the_plus_icon_falls_back_to_the_list_when_the_system_dialog_is_unavailable() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}click-at /chat/composer/chips/0/rect\nwait-for 5000 /dialog/open == true\ndialog unavailable\nwait-for 15000 /quickInput/items contains \"a.txt\"\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    assert!(state(&e, "d.json")["quickInput"]["items"].to_string().contains("a.txt"));
}

/// The command of the old list still opens the list.
#[test]
fn the_attach_file_command_still_opens_the_list() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}cmd workbench.action.chat.attachFile\nwait-for 15000 /quickInput/items contains \"a.txt\"\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    assert_eq!(state(&e, "d.json")["dialog"]["open"], false);
}

// ---- `@` as a popup at the input ----
// The popup belongs to the chat input (editor panel and Agent Mode alike): it opens at the
// caret, the text between the `@` and the caret is the query, Enter / Tab accept (never send),
// Esc leaves the text. A remote window keeps the server's list (the Quick Pick; `remote()`).

fn at(st: &Value) -> &Value {
    &view(st)["at"]
}

fn rect4(r: &Value) -> [f64; 4] {
    [r[0].as_f64().unwrap(), r[1].as_f64().unwrap(), r[2].as_f64().unwrap(), r[3].as_f64().unwrap()]
}

#[test]
fn at_popup_opens_at_the_input_with_files_and_folders_and_follows_a_resize() {
    let e = claude_env();
    ok(&e, &format!("{OPEN_CLAUDE}{}", dump(&e, "layout.json")));
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 5000 /agent/view/at/open == true\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\n{}resize 900 600\nsettle\n{}",
        dump(&e, "at.json"),
        dump(&e, "small.json")
    );
    ok(&e, &s);
    let a = state(&e, "at.json");
    assert!(a["quickInput"].is_null(), "not the centred Quick Pick: {}", a["quickInput"]);
    let items = at(&a)["items"].to_string();
    assert!(items.contains("a.txt") && items.contains("src/"), "files and folders: {items}");
    for st in [&a, &state(&e, "small.json")] {
        let (pop, input) = (rect4(&at(st)["rect"]), rect4(&at(st)["inputRect"]));
        assert!(pop[1] + pop[3] <= input[1] + 1.0, "above the input: popup {pop:?} input {input:?}");
        let caret = rect4(&at(st)["caret"]);
        assert!(pop[0] <= caret[0] + 1.0 && pop[0] + pop[2] >= caret[0], "at the caret: popup {pop:?} caret {caret:?}");
        assert!(at(st)["rows"].as_array().unwrap().len() <= 8, "a bounded number of rows");
    }
    assert_eq!(view(&a)["input"], "@");
}

#[test]
fn at_popup_narrows_as_you_type_and_backspace_over_the_at_closes_it() {
    let e = claude_env();
    std::fs::create_dir_all(e.ws.join("docs/deep")).unwrap();
    std::fs::write(e.ws.join("docs/deep/zebra.md"), "z\n").unwrap();
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 5000 /agent/view/at/items contains \"docs/\"\ntype zeb\nwait-for 5000 /agent/view/at/items/0 == \"zebra.md\"\n{}key backspace\nkey backspace\nkey backspace\nwait-for 5000 /agent/view/at/items contains \"docs/\"\n{}key backspace\nsettle\n{}",
        dump(&e, "zeb.json"),
        dump(&e, "back.json"),
        dump(&e, "closed.json")
    );
    ok(&e, &s);
    let z = state(&e, "zeb.json");
    assert_eq!(at(&z)["items"], json!(["zebra.md"]), "{}", at(&z));
    assert_eq!(view(&z)["input"], "@zeb");
    assert_eq!(at(&z)["query"], "zeb");
    assert_eq!(view(&state(&e, "back.json"))["input"], "@");
    let c = state(&e, "closed.json");
    assert_eq!(at(&c)["open"], false, "Backspace over the @ closes it");
    assert_eq!(view(&c)["input"], "");
}

#[test]
fn at_popup_enter_accepts_and_does_not_send_and_a_folder_is_a_reference() {
    let e = claude_env();
    let s = format!(
        "{OPEN_CLAUDE}type hi @a.t\nwait-for 5000 /agent/view/at/items/0 == \"a.txt\"\nkey enter\nsettle\n{}type @sr\nwait-for 5000 /agent/view/at/items/0 == \"src/\"\nkey enter\nsettle\n{}type again @\nwait-for 5000 /agent/view/at/open == true\n{}",
        dump(&e, "file.json"),
        dump(&e, "folder.json"),
        dump(&e, "second.json")
    );
    ok(&e, &s);
    let f = state(&e, "file.json");
    assert_eq!(view(&f)["attachments"], json!(["a.txt"]), "{}", view(&f));
    assert_eq!(view(&f)["input"], "hi ", "the @query span became the chip");
    assert_eq!(at(&f)["open"], false);
    assert!(user_messages(&e).is_empty(), "Enter accepted the file, it did not send the message");
    let d = state(&e, "folder.json");
    let kinds = view(&d)["attachmentKinds"].as_array().unwrap().clone();
    assert_eq!(kinds.len(), 2, "{kinds:?}");
    assert_eq!(kinds[1]["dir"], true, "a folder reference: {kinds:?}");
    assert_eq!(view(&state(&e, "second.json"))["input"], "hi again @", "a second @ later in the message works");
}

#[test]
fn at_popup_tab_accepts_without_moving_focus_and_a_secret_is_refused() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @b.t\nwait-for 5000 /agent/view/at/items/0 == \"b.txt\"\nkey tab\nsettle\n{}type @.en\nwait-for 5000 /agent/view/at/items contains \".env\"\nkey tab\nsettle\n{}", dump(&e, "tab.json"), dump(&e, "secret.json"));
    ok(&e, &s);
    let t = state(&e, "tab.json");
    assert_eq!(view(&t)["attachments"], json!(["b.txt"]));
    assert_eq!(view(&t)["focus"], Value::Null, "the focus stays in the input");
    let x = state(&e, "secret.json");
    assert_eq!(view(&x)["attachments"], json!(["b.txt"]));
    assert!(x["agent"]["extras"].to_string().contains(".env was not attached: it looks like it holds secrets"), "{}", x["agent"]["extras"]);
}

#[test]
fn at_popup_escape_leaves_the_text_and_a_mid_word_at_does_not_open_it() {
    let e = claude_env();
    let s = format!(
        "{OPEN_CLAUDE}type @a\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\nkey escape\nsettle\n{}key ctrl+a\nkey backspace\ntype me@\nsettle\n{}key ctrl+a\nkey backspace\ntype @a\nwait-for 5000 /agent/view/at/open == true\nkey space\nsettle\n{}",
        dump(&e, "esc.json"),
        dump(&e, "mid.json"),
        dump(&e, "space.json")
    );
    ok(&e, &s);
    let x = state(&e, "esc.json");
    assert_eq!(view(&x)["input"], "@a", "Esc leaves @query as typed text");
    assert_eq!(at(&x)["open"], false);
    assert!(user_messages(&e).is_empty());
    let m = state(&e, "mid.json");
    assert_eq!(view(&m)["input"], "me@");
    assert_eq!(at(&m)["open"], false, "an @ inside a word (an address) opens nothing");
    let sp = state(&e, "space.json");
    assert_eq!(view(&sp)["input"], "@a ", "a space leaves the text as typed");
    assert_eq!(at(&sp)["open"], false);
}

#[test]
fn at_popup_says_why_when_it_is_empty() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @qqqq\nwait-for 5000 /agent/view/at/message == \"No matching files\"\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    assert_eq!(at(&state(&e, "d.json"))["open"], true, "it stays open and says why");
}

#[test]
fn at_popup_wheel_scrolls_hover_selects_and_a_click_on_a_row_accepts() {
    let e = claude_env();
    for i in 0..14 {
        std::fs::write(e.ws.join(format!("f{i:02}.txt")), "x\n").unwrap();
    }
    let s = format!(
        "{OPEN_CLAUDE}type @f\nwait-for 5000 /agent/view/at/items/13 == \"f13.txt\"\n{}scroll-at /agent/view/at/rect 5\nsettle\n{}move-to /agent/view/at/rows/3/rect\nsettle\n{}click-at /agent/view/at/rows/1/rect\nsettle\n{}",
        dump(&e, "before.json"),
        dump(&e, "wheel.json"),
        dump(&e, "hover.json"),
        dump(&e, "click.json")
    );
    ok(&e, &s);
    let b = state(&e, "before.json");
    assert_eq!(at(&b)["scroll"], 0);
    assert_eq!(at(&b)["rows"].as_array().unwrap().len(), 8, "a bounded number of rows");
    assert!(at(&state(&e, "wheel.json"))["scroll"].as_u64().unwrap() >= 1, "the wheel scrolls the rows");
    let h = state(&e, "hover.json");
    assert_eq!(at(&h)["selected"], at(&h)["rows"][3]["index"], "the row under the pointer is selected");
    let c = state(&e, "click.json");
    assert_eq!(view(&c)["attachments"].as_array().map(Vec::len), Some(1), "a click on a row accepts it: {}", view(&c));
    assert_eq!(at(&c)["open"], false);
    assert!(user_messages(&e).is_empty(), "nothing under the popup was pressed");
}

// ---- the span is checked again, the list is reused and stopped, small panels ----

/// `run` with extra environment of the client (test hooks), a remote host or not.
fn run_env(e: &Env, script: &str, args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
    if remote() { run_remote(e, script, args, env) } else { run_local_env(e, script, args, env) }
}

/// Ctrl+Enter (Send Now) with the popup open sends the text and the popup goes with it: it is not
/// left painted over the empty input to attach a row to the next message.
#[test]
fn at_popup_closes_when_the_message_is_sent_with_ctrl_enter() {
    let e = claude_env();
    let s = format!(
        "{OPEN_CLAUDE}type @a.t\nwait-for 5000 /agent/view/at/items/0 == \"a.txt\"\nkey ctrl+enter\nwait-for 20000 /agent/conns/0/turns/0/running == false\nsettle\n{}type next\nkey enter\nwait-for 20000 /agent/conns/0/turns/1/running == false\n{}",
        dump(&e, "sent.json"),
        dump(&e, "next.json")
    );
    ok(&e, &s);
    let d = state(&e, "sent.json");
    assert_eq!(at(&d)["open"], false, "the popup closed with the send: {}", at(&d));
    assert_eq!(view(&d)["input"], "");
    assert_eq!(d["agent"]["attach"]["active"], false, "its list state is closed too");
    let n = state(&e, "next.json");
    assert_eq!(view(&n)["attachments"], json!([]), "nothing is attached to the next message");
    assert_eq!(user_messages(&e).len(), 2);
}

/// Shift+Enter (a new line) ends the word: the popup closes and the text stays.
#[test]
fn at_popup_closes_on_shift_enter() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @a.t\nwait-for 5000 /agent/view/at/items/0 == \"a.txt\"\nkey shift+enter\nsettle\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    assert_eq!(at(&d)["open"], false, "{}", at(&d));
    assert_eq!(view(&d)["input"], "@a.t\n");
    assert!(view(&d)["attachments"].as_array().unwrap().is_empty());
}

/// A second `@` in the word (key repeat, `@foo@`) refreshes the query instead of leaving it stale.
#[test]
fn a_second_at_in_the_word_refreshes_the_query() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @a\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\ntype @\nwait-for 5000 /agent/view/at/message == \"No matching files\"\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    assert_eq!(at(&d)["query"], "a@", "{}", at(&d));
    assert_eq!(view(&d)["input"], "@a@");
}

/// The input losing the focus closes the popup and its list state (and stops its walk).
#[test]
fn at_popup_state_is_closed_when_the_input_loses_the_focus() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @a\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\ncmd workbench.action.focusActiveEditorGroup\nsettle\nwait-for 5000 /agent/attach/active == false\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    assert_eq!(at(&d)["open"], false);
    assert_eq!(d["agent"]["attach"]["active"], false, "{}", d["agent"]["attach"]);
    assert_eq!(d["agent"]["attach"]["cancelled"], true, "its walk was told to stop");
}

/// Esc and `@` again does not walk the folder again while the last list is fresh, and a close stops
/// the walk in progress.
#[test]
fn at_popup_reuses_the_finished_list_and_cancels_on_close() {
    let e = claude_env();
    let s = format!(
        "{OPEN_CLAUDE}type @\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\nkey escape\nsettle\n{}key space\ntype @\nwait-for 5000 /agent/view/at/open == true\nwait-for 5000 /agent/view/at/items contains \"a.txt\"\n{}",
        dump(&e, "closed.json"),
        dump(&e, "again.json")
    );
    let (code, out) = run_env(&e, &s, &[&p(&e.ws)], &[("FERRUM_TEST_AT_FRESH_MS", "600000")]);
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "closed.json");
    assert_eq!(c["agent"]["attach"]["cancelled"], true, "closing stops the walk");
    assert_eq!(c["agent"]["attach"]["walks"], 1);
    let a = state(&e, "again.json");
    assert_eq!(a["agent"]["attach"]["walks"], 1, "the finished list was reused: no second walk: {}", a["agent"]["attach"]);
    assert_eq!(a["agent"]["attach"]["cancelled"], false);
}

/// A small panel: the popup stays inside it (fewer rows), above or below the input.
#[test]
fn at_popup_stays_inside_a_small_panel() {
    let e = claude_env();
    for i in 0..14 {
        std::fs::write(e.ws.join(format!("f{i:02}.txt")), "x\n").unwrap();
    }
    let s = format!("{OPEN_CLAUDE}resize 700 300\nsettle\ntype @f\nwait-for 5000 /agent/view/at/items/13 == \"f13.txt\"\nsettle\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    let (pop, aux) = (rect4(&at(&d)["rect"]), rect4(&d["rects"]["aux"]));
    assert!(pop[1] >= aux[1] - 0.5 && pop[1] + pop[3] <= aux[1] + aux[3] + 0.5, "popup {pop:?} inside the panel {aux:?}");
    assert!(at(&d)["fit"].as_u64().unwrap() >= 1, "{}", at(&d));
}

/// A window without a folder: `@` opens the popup and says what is missing (it does not open the
/// centred list of open files).
#[test]
fn at_without_a_folder_says_so_in_the_popup() {
    if remote() {
        // (a remote window always has a folder)
        return;
    }
    let e = claude_env();
    // (Agent Mode's chat without a project: the window has no folder, the chat has its input)
    let s = format!("cmd ferrum.agentMode.test.newChatNoProject\ncmd workbench.action.chat.open\nwait-for 30000 /agent/availKind/claude-code != \"detecting\"\nsettle\ntype @\nwait-for 5000 /agent/view/at/open == true\nsettle\n{}", dump(&e, "d.json"));
    let (scratch, xdg) = (e.root.join("scratch"), e.root.join("xdg"));
    let (code, out) = run_local_env(&e, &s, &[], &[("FERRUM_SCRATCH_DIR", &p(&scratch)), ("XDG_DATA_HOME", &p(&xdg))]);
    assert_eq!(code, 0, "{out}");
    let d = state(&e, "d.json");
    assert_eq!(at(&d)["message"], "Open a folder to mention files", "{}", at(&d));
    assert!(d["quickInput"].is_null(), "not the centred list: {}", d["quickInput"]);
}

/// Enter (and Tab) with the popup open but no row to take (nothing matches): the popup closes, the
/// text stays and nothing is sent.
#[test]
fn enter_in_a_popup_without_rows_closes_it_and_sends_nothing() {
    let e = claude_env();
    let s = format!("{OPEN_CLAUDE}type @qqqq\nwait-for 5000 /agent/view/at/message == \"No matching files\"\nkey enter\nsettle\nwait 300\n{}", dump(&e, "d.json"));
    ok(&e, &s);
    let d = state(&e, "d.json");
    assert_eq!(at(&d)["open"], false, "the popup closed: {}", at(&d));
    assert_eq!(view(&d)["input"], "@qqqq", "the text stays");
    assert!(user_messages(&e).is_empty(), "nothing was sent");
    assert_eq!(view(&d)["attachments"], json!([]));
}
