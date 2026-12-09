//! "Add a terminal agent", a form in the chat's
//! body, and the plain statement of what a terminal agent is.
//!
//! * The form is a page of the chat (never a Quick Pick): four one-line fields (Name, Command,
//!   Arguments, Arguments to continue), the exact argument list Ferrum will pass, the statement,
//!   the warning about keys, and Add / Cancel (both secondary: no accent fill). It never asks for an
//!   environment value: those, the icon letter and the bell are set in `settings.json`.
//! * Add validates through `terminal_agent::parse` only (the whole list as it will be, the new
//!   entry last), words a refusal under its field, and writes nothing on any error. It appends
//!   to the USER layer's list as read from the file at the click (entries the parser rejects
//!   stay as they were) and writes it with `termchat::set_user` (`Settings::set_user`, this
//!   window's own write: no "changed outside" notice). Then a new chat with the agent, which
//!   shows the first-run dialog; Add itself starts nothing.
//! * Nothing typed is logged, put in a notice or shown outside the form's own dump
//!   (`/chat/addTerminalAgent`: the fields' values and the preview).
//! * The Command field is ONE program: it is never split, never given to a shell.

use super::super::Workbench;
use crate::view_kit;
use ferrum_agent::policy::reveal;
use ferrum_agent::terminal_agent::{self, KEY, MAX_AGENTS, NAME_FORMAT_REASON, NAME_MAX, NAME_RESERVED_REASON, NAME_TAKEN_REASON};
use ferrum_gfx::ui::TextInput;
use ferrum_gfx::{Cx, Event, FontId, Key, MouseButton, Point, Rect, Scene};
use serde_json::{Map, Value, json};

/// What a terminal agent is (the paragraph of the form): the form, the
/// first-run dialog, the strip's Learn more and the About page show it.
pub const STATEMENT: &str = "A terminal agent runs in its own terminal inside the chat. Ferrum does not see or control what it does: no permission cards, no modes, no attachments, no edit attribution, and no Vault. Its own prompts in the terminal are all there is. It runs with your own rights in this folder and may read configuration files Ferrum does not know. Ferrum asks before the first start in a folder and lists the agent configuration files it knows, stops the program when the chat closes, and lists the files that changed in Review.";

/// The statement in one line, under a terminal agent's name in the pickers.
pub const STATEMENT_SHORT: &str = "Terminal agent \u{b7} no permission cards, modes, attachments, edit attribution or Vault";

/// Where a terminal agent's notices come from.
pub const NOTICES: &str = "Waiting and done notices come from the program: a bell, a terminal notification, its exit.";

/// The warning about keys (exactly).
pub const KEY_WARNING: &str = "Do not put a key in the arguments or the environment; they are stored and shown as plain text.";

/// What the form does not set.
pub const SETTINGS_LINE: &str = "Environment variables, the icon letter and what a bell means are set in settings.json.";

pub const TITLE: &str = "Add a terminal agent";

/// The refusals of a name, in words (the brief's texts).
pub const NAME_RESERVED: &str = "This name is reserved for a built-in agent.";
pub const NAME_TAKEN: &str = "Another agent already has this name.";
pub const NAME_CHARS: &str = "Use letters, digits, spaces and . _ - + ( ) only.";
pub const NAME_LENGTH: &str = "The name must be 1 to 40 characters.";

/// The form's fields: dump id, label, hint.
const FIELDS: [(&str, &str, &str); 4] = [
    ("name", "Name", ""),
    ("command", "Command", "A program name or a full path."),
    ("arguments", "Arguments", "Separated by spaces; use \"quotes\" for one with spaces."),
    ("continueArguments", "Arguments to continue", "Optional: how this agent resumes its last conversation."),
];

/// The buttons, in keyboard order after the fields.
const BUTTONS: [(&str, &str); 3] = [("openSettings", "Open settings.json"), ("add", "Add"), ("cancel", "Cancel")];

/// The keyboard stops: the four fields, then the three buttons.
const STOPS: usize = 7;

/// The form while it is open (`AgentService::add_form`).
pub struct Form {
    /// The fields' live controls (one line each: a typed line break becomes a space).
    pub inputs: [TextInput; 4],
    /// The refusal under each field, in words.
    pub errors: [Option<String>; 4],
    /// A refusal that is no field's (the list in the file, the write).
    pub error: Option<String>,
    /// The keyboard stop (0 to 3 the fields, 4 to 6 the buttons).
    pub focus: usize,
    /// The hovered button.
    hover: Option<usize>,
    /// The scroll offset of a form taller than the chat's body.
    scroll: f32,
    /// The last paint: the form's area, the fields' boxes, the buttons.
    area: Rect,
    fields: [Rect; 4],
    buttons: [Rect; 3],
    content_h: f32,
    /// The height of the part that scrolls.
    view_h: f32,
}

impl Form {
    fn new() -> Form {
        let mut inputs: [TextInput; 4] = Default::default();
        inputs[0].placeholder = "Gemini CLI".into();
        inputs[1].placeholder = "gemini".into();
        inputs[3].placeholder = "--resume".into();
        Form { inputs, errors: Default::default(), error: None, focus: 0, hover: None, scroll: 0.0, area: Rect::ZERO, fields: [Rect::ZERO; 4], buttons: [Rect::ZERO; 3], content_h: 0.0, view_h: 0.0 }
    }
}

impl Form {
    /// Zeroize what the fields hold (their text, undo steps and preedit) and the refusals.
    fn wipe(&mut self) {
        for i in &mut self.inputs {
            i.wipe();
        }
        self.errors = Default::default();
        self.error = None;
    }
}

impl Default for Form {
    fn default() -> Self {
        Form::new()
    }
}

/// The form's commands (registered by `features::install` inside the feature's scope: tagged
/// `terminalAgents`). Neither is externally callable. Listed in the palette only where
/// the old definitions exist (`termchat::old_definitions_on`: a debug build's test run); elsewhere
/// they do nothing.
pub fn register(wb: &mut Workbench) {
    use crate::commands::Command;
    let c = &mut wb.commands;
    c.register(Command::new("workbench.action.chat.addTerminalAgent", "Add Terminal Agent...", |wb, cx, _| open(wb, cx)).category("Chat").palette_when(super::old_definitions_on));
    c.register(Command::new("workbench.action.chat.manageTerminalAgents", "Manage Terminal Agents...", |wb, cx, _| manage(wb, cx)).category("Chat").palette_when(super::old_definitions_on));
}

/// `workbench.action.chat.addTerminalAgent` and the pickers' "Add a terminal agent...": the
/// chat with the form in its body. While the feature is off: its off text only.
pub fn open(wb: &mut Workbench, cx: &mut Cx) {
    // no definition is added where none is read
    if !super::old_definitions_on(wb) {
        return;
    }
    if !crate::features::terminal_agents_on(wb) {
        wb.notify(crate::notify::Level::Info, crate::features::terminal_agents_off_text(wb));
        return;
    }
    crate::agent::open_chat(wb, cx);
    super::super::history_tab::close(wb);
    wb.agent.add_form = Some(Form::new());
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

/// Close the form; nothing is written.
pub fn close(wb: &mut Workbench) {
    // every way out (Cancel, Escape, Add, the feature off, another page of the
    // chat): the fields' text and undo steps are zeroized before the form is dropped
    if let Some(mut f) = wb.agent.add_form.take() {
        f.wipe();
        wb.agent.chat_dirty = true;
    }
}

/// The form is open (and the feature in effect: a form left open when it was turned off is closed).
pub fn is_open(wb: &mut Workbench) -> bool {
    if wb.agent.add_form.is_some() && !crate::features::terminal_agents_on(wb) {
        close(wb);
    }
    wb.agent.add_form.is_some()
}

/// `workbench.action.chat.manageTerminalAgents`: the user `settings.json`, at the list.
pub fn manage(wb: &mut Workbench, cx: &mut Cx) {
    // no list of definitions where none is read
    if !super::old_definitions_on(wb) {
        return;
    }
    if !crate::features::terminal_agents_on(wb) {
        wb.notify(crate::notify::Level::Info, crate::features::terminal_agents_off_text(wb));
        return;
    }
    open_user_settings_at(wb, cx, KEY);
}

/// The user `settings.json` in the editor, the cursor on `key`'s line when the file has it
/// (as `lsp::supervision::configure_limit` does: the file is read once, at most 1 MB, on the UI
/// thread, as the editor's own open of it is).
pub fn open_user_settings_at(wb: &mut Workbench, cx: &mut Cx, key: &str) {
    let path = wb.settings.user_path().to_path_buf();
    wb.run_command(cx, "workbench.action.openSettingsJson", &Value::Null);
    let text = small_file_text(&path).unwrap_or_default();
    let needle = format!("\"{key}\"");
    if let Some((row, line)) = text.lines().enumerate().find(|(_, l)| l.contains(&needle)) {
        let col = line.find(&needle).map_or(0, |c| line[..c].chars().count());
        wb.open_file(cx, &path, crate::workbench::OpenOptions { goto: Some((row as u32 + 1, col as u32 + 1)), focus: true, ..Default::default() });
    }
}

/// The text of `path` when it is a regular file of at most 1 MB (a FIFO or a
/// device at the settings path is never opened, so it cannot block the UI thread).
fn small_file_text(path: &std::path::Path) -> Option<String> {
    std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= 1 << 20)?;
    std::fs::read_to_string(path).ok()
}

// ------------------------------------------------------------------ what the form holds

/// One word of the preview: revealed, in `[…]` when it is empty or holds a space (so the
/// list's words can be told apart).
fn word(s: &str) -> String {
    let r = reveal(s);
    if s.is_empty() || s.chars().any(char::is_whitespace) { format!("[{r}]") } else { r }
}

/// "Ferrum starts" and "Continue runs": the program and the exact argument lists, when the
/// fields give them.
fn preview(f: &Form) -> (Option<String>, Option<String>) {
    let command = f.inputs[1].text();
    if command.is_empty() {
        return (None, None);
    }
    let line = |args: &[String]| std::iter::once(word(command)).chain(args.iter().map(|a| word(a))).collect::<Vec<_>>().join(" ");
    // no list while the field does not split (an unclosed quote)
    let starts = terminal_agent::split_args(f.inputs[2].text()).ok().map(|a| line(&a));
    let resume = f.inputs[3].text();
    let continues = match terminal_agent::split_args(resume) {
        Ok(a) if !a.is_empty() => Some(line(&a)),
        _ => None,
    };
    (starts, continues)
}

/// `parse`'s reason for the new entry, in words, and the field it is under (`None`: the form's).
fn worded(reason: &str, name: &str) -> (Option<usize>, String) {
    let sentence = |s: &str| {
        let mut c = s.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
    };
    if reason == NAME_FORMAT_REASON {
        let long = name.is_empty() || name.chars().count() > NAME_MAX;
        return (Some(0), if long { NAME_LENGTH } else { NAME_CHARS }.to_string());
    }
    if reason == NAME_RESERVED_REASON {
        return (Some(0), NAME_RESERVED.into());
    }
    if reason == NAME_TAKEN_REASON {
        return (Some(0), NAME_TAKEN.into());
    }
    if reason.starts_with("The name") || reason.starts_with("The id") {
        return (Some(0), reason.into());
    }
    if reason.starts_with("command") {
        return (Some(1), sentence(reason));
    }
    // the setting's field names are worded as the form labels the fields
    let labelled = |r: &str| sentence(&r.split(' ').map(|w| match w { "resumeArgs" => "Arguments to continue", "args" => "Arguments", w => w }).collect::<Vec<_>>().join(" "));
    if reason.starts_with("args and resumeArgs") {
        return (Some(2), labelled(reason));
    }
    if reason.split(' ').any(|w| w == "resumeArgs") {
        return (Some(3), labelled(reason));
    }
    if reason.split(' ').any(|w| w == "args") {
        return (Some(2), labelled(reason));
    }
    (None, reason.into())
}

/// Add: validate, append to the user layer's list read now, write, then a new chat with it.
fn add(wb: &mut Workbench, cx: &mut Cx) {
    let Some(f) = wb.agent.add_form.as_mut() else { return };
    f.errors = Default::default();
    f.error = None;
    let name = f.inputs[0].text().to_string();
    let command = f.inputs[1].text().to_string();
    let args = terminal_agent::split_args(f.inputs[2].text());
    let resume_line = f.inputs[3].text().to_string();
    let resume = if resume_line.trim().is_empty() { Ok(None) } else { terminal_agent::split_args(&resume_line).map(Some) };
    if let Err(e) = &args {
        f.errors[2] = Some(e.clone());
    }
    if let Err(e) = &resume {
        f.errors[3] = Some(e.clone());
    }
    let (Ok(args), Ok(resume)) = (args, resume) else {
        cx.request_redraw();
        return;
    };
    // the user layer as the file holds it now (an edit made while the form was open is kept)
    wb.settings.reload_from_disk();
    let existing = match ferrum_workspace::settings::lookup(wb.settings.user_layer(), KEY) {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) => list,
        Some(_) => return refuse(wb, cx, None, &format!("The setting {KEY} in settings.json is not a list; nothing was written.")),
    };
    if existing.len() >= MAX_AGENTS {
        return refuse(wb, cx, None, &format!("Only the first {MAX_AGENTS} terminal agents are read; remove one in settings.json first."));
    }
    let taken: Vec<String> = existing.iter().filter_map(|v| v.get("id").and_then(Value::as_str).map(str::to_string)).collect();
    let id = terminal_agent::id_from_name(&name, &taken);
    let mut o = Map::new();
    o.insert("id".into(), json!(id));
    o.insert("name".into(), json!(name));
    o.insert("command".into(), json!(command));
    o.insert("args".into(), json!(args));
    if let Some(r) = resume {
        o.insert("resumeArgs".into(), json!(r));
    }
    let mut list = existing.clone();
    list.push(Value::Object(o));
    // the same check as every read of the list: the other agents' names it must not take
    let other_names: Vec<String> = wb.agent.entries.iter().map(|e| e.display_name.clone()).collect();
    let (agents, rejected) = terminal_agent::parse(Some(&Value::Array(list)), &other_names);
    if let Some(r) = rejected.iter().find(|r| r.index == existing.len()) {
        let (field, words) = worded(&r.reason, &name);
        return refuse(wb, cx, field, &words);
    }
    let Some(agent) = agents.iter().find(|a| a.id == id) else {
        return refuse(wb, cx, None, "The agent could not be added; nothing was written.");
    };
    let mut value = existing;
    value.push(agent.to_json());
    if super::set_user(wb, Value::Array(value)).is_err() {
        // (the error's words may name the file's contents: not shown, not logged)
        return refuse(wb, cx, None, "settings.json could not be written; nothing was added.");
    }
    close(wb);
    super::new_chat(wb, cx, &format!("{}{id}", terminal_agent::ID_PREFIX));
    cx.request_redraw();
}

fn refuse(wb: &mut Workbench, cx: &mut Cx, field: Option<usize>, words: &str) {
    if let Some(f) = wb.agent.add_form.as_mut() {
        match field {
            Some(i) => {
                f.errors[i] = Some(words.to_string());
                f.focus = i;
            }
            None => f.error = Some(words.to_string()),
        }
    }
    wb.agent.chat_dirty = true;
    cx.request_redraw();
}

fn press(wb: &mut Workbench, cx: &mut Cx, button: usize) {
    match button {
        0 => open_user_settings_at(wb, cx, KEY),
        1 => add(wb, cx),
        _ => close(wb),
    }
    cx.request_redraw();
}

// ------------------------------------------------------------------ paint

/// Laid-out pieces: each one's rect and what it is.
type Pieces = Vec<(Rect, Piece)>;

enum Piece {
    Title,
    Label(usize),
    Field(usize),
    Hint(usize),
    Error(String),
    Preview(&'static str, String),
    Text(String),
    Strong(String),
    FormError(String),
    Button(usize),
}

/// The pieces of the form at width `w` (relative to its top-left; the footer's to the footer's
/// top-left), the height of the part that scrolls and the footer's (Add and Cancel, and a
/// refusal that is no field's: always in view).
fn layout(f: &Form, cx: &mut Cx, m: &crate::workbench::Metrics, w: f32) -> (Pieces, f32, Pieces, f32) {
    let pad = m.px(16.0);
    let inner = (w - 2.0 * pad).max(m.px(40.0));
    let line_h = m.px(18.0);
    let mut out = Vec::new();
    let mut y = m.px(12.0);
    let wrap = |cx: &mut Cx, out: &mut Vec<(Rect, Piece)>, y: &mut f32, text: &str, size: f32, strong: bool| {
        let font = if strong { crate::workbench::UI_SEMIBOLD } else { FontId::UI };
        let lines = view_kit::wrap_detail(text, inner, |s| cx.text().shape(s, font, size, ferrum_gfx::Color::WHITE).width());
        for l in lines {
            out.push((Rect::new(pad, *y, inner, line_h), if strong { Piece::Strong(l) } else { Piece::Text(l) }));
            *y += line_h;
        }
    };
    out.push((Rect::new(pad, y, inner, m.px(24.0)), Piece::Title));
    y += m.px(34.0);
    for i in 0..4 {
        out.push((Rect::new(pad, y, inner, line_h), Piece::Label(i)));
        y += line_h + m.px(2.0);
        out.push((Rect::new(pad, y, inner, m.px(26.0)), Piece::Field(i)));
        y += m.px(28.0);
        if !FIELDS[i].2.is_empty() {
            out.push((Rect::new(pad, y, inner, line_h), Piece::Hint(i)));
            y += line_h;
        }
        if let Some(e) = &f.errors[i] {
            let lines = view_kit::wrap_detail(e, inner, |s| cx.text().shape(s, FontId::UI, m.ui_small, ferrum_gfx::Color::WHITE).width());
            for l in lines {
                out.push((Rect::new(pad, y, inner, line_h), Piece::Error(l)));
                y += line_h;
            }
        }
        y += m.px(10.0);
    }
    let (starts, continues) = preview(f);
    out.push((Rect::new(pad, y, inner, line_h), Piece::Preview("Ferrum starts:", starts.unwrap_or_default())));
    y += line_h;
    if let Some(c) = continues {
        out.push((Rect::new(pad, y, inner, line_h), Piece::Preview("Continue runs:", c)));
        y += line_h;
    }
    y += m.px(12.0);
    wrap(cx, &mut out, &mut y, STATEMENT, m.ui_small, false);
    y += m.px(10.0);
    wrap(cx, &mut out, &mut y, NOTICES, m.ui_small, false);
    y += m.px(10.0);
    wrap(cx, &mut out, &mut y, SETTINGS_LINE, m.ui_small, false);
    y += m.px(6.0);
    let bw = |cx: &mut Cx, label: &str| cx.text().shape(label, FontId::UI, m.ui, ferrum_gfx::Color::WHITE).width() + m.px(24.0);
    let open_w = bw(cx, BUTTONS[0].1);
    out.push((Rect::new(pad, y, open_w.min(inner), m.px(26.0)), Piece::Button(0)));
    y += m.px(26.0) + m.px(8.0);
    // the footer
    let mut foot = Vec::new();
    let mut fy = m.px(10.0);
    // the key warning is in view whenever Add is: first in the footer, in bold
    wrap(cx, &mut foot, &mut fy, KEY_WARNING, m.ui_small, true);
    fy += m.px(8.0);
    if let Some(e) = &f.error {
        let lines = view_kit::wrap_detail(e, inner, |s| cx.text().shape(s, FontId::UI, m.ui_small, ferrum_gfx::Color::WHITE).width());
        for l in lines {
            foot.push((Rect::new(pad, fy, inner, line_h), Piece::FormError(l)));
            fy += line_h;
        }
        fy += m.px(6.0);
    }
    let add_w = bw(cx, BUTTONS[1].1).max(m.px(64.0));
    let cancel_w = bw(cx, BUTTONS[2].1).max(m.px(64.0));
    foot.push((Rect::new(pad, fy, add_w, m.px(26.0)), Piece::Button(1)));
    foot.push((Rect::new(pad + add_w + m.px(8.0), fy, cancel_w, m.px(26.0)), Piece::Button(2)));
    fy += m.px(26.0) + m.px(12.0);
    (out, y, foot, fy)
}

/// Paint the form in `area` (the chat's body). `focused`: the chat has the keyboard and no
/// header button has it.
pub fn paint(wb: &mut Workbench, scene: &mut Scene, cx: &mut Cx, area: Rect, focused: bool) {
    let m = wb.m;
    let th = wb.theme.clone();
    let Some(f) = wb.agent.add_form.as_mut() else { return };
    let (pieces, content_h, foot, foot_h) = layout(f, cx, &m, area.w);
    // the part that scrolls, and the footer under it (pinned to the bottom when they do not fit)
    let body = Rect::new(area.x, area.y, area.w, (area.h - foot_h).max(0.0));
    f.area = area;
    f.content_h = content_h;
    let view_h = body.h;
    f.scroll = f.scroll.clamp(0.0, (content_h - view_h).max(0.0));
    // keep the focused stop in view
    let stop_rect = pieces.iter().find_map(|(r, p)| match p {
        Piece::Field(i) if *i == f.focus => Some(*r),
        Piece::Button(b) if b + 4 == f.focus => Some(*r),
        _ => None,
    });
    if let Some(r) = stop_rect {
        if r.y - m.px(8.0) < f.scroll {
            f.scroll = (r.y - m.px(8.0)).max(0.0);
        } else if r.bottom() + m.px(8.0) > f.scroll + view_h {
            f.scroll = (r.bottom() + m.px(8.0) - view_h).max(0.0);
        }
    }
    f.view_h = view_h;
    // (a panel too short for the footer: the footer starts at the top, the warning first, and
    // what does not fit, Add and Cancel at the end, is cut; the body gets no height)
    let foot_y = (area.y + content_h - f.scroll).min(area.bottom() - foot_h).max(area.y);
    if content_h > view_h {
        // a divider over a pinned footer
        scene.fill_rect(Rect::new(area.x, foot_y, area.w, 1.0), th.panel_border);
    }
    let pieces: Vec<(Rect, Piece, Rect)> = pieces
        .into_iter()
        .map(|(r, p)| (Rect::new(area.x + r.x, area.y + r.y - f.scroll, r.w, r.h), p, body))
        .chain(foot.into_iter().map(|(r, p)| (Rect::new(area.x + r.x, foot_y + r.y, r.w, r.h), p, area)))
        .collect();
    let style = view_kit::input_style(&th, &m);
    for (r, p, clip) in &pieces {
        let r = *r;
        if !r.intersects(clip) {
            if let Piece::Field(i) = p {
                f.fields[*i] = Rect::ZERO;
            }
            if let Piece::Button(b) = p {
                f.buttons[*b] = Rect::ZERO;
            }
            continue;
        }
        scene.push_clip(*clip);
        match p {
            Piece::Title => {
                let l = cx.text().shape(TITLE, crate::workbench::UI_SEMIBOLD, m.px(13.0), th.text_strong);
                scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
            }
            Piece::Label(i) => text(scene, cx, FIELDS[*i].1, crate::workbench::UI_SEMIBOLD, m.ui_small, th.fg, r),
            Piece::Hint(i) => text(scene, cx, FIELDS[*i].2, FontId::UI, m.ui_small, th.desc_fg, r),
            Piece::Error(t) | Piece::FormError(t) => text(scene, cx, t, FontId::UI, m.ui_small, th.error_fg, r),
            Piece::Field(i) => {
                let input = &mut f.inputs[*i];
                input.style = style;
                input.set_focused(focused && f.focus == *i);
                input.paint(scene, cx, r);
                if f.errors[*i].is_some() {
                    scene.border(r, 1.0, m.px(6.0), th.error_fg);
                }
                f.fields[*i] = r.intersect(clip);
            }
            Piece::Preview(label, value) => {
                let lw = m.px(92.0);
                text(scene, cx, label, FontId::UI, m.ui_small, th.desc_fg, Rect::new(r.x, r.y, lw, r.h));
                text(scene, cx, value, FontId::MONO, m.ui_small, th.fg, Rect::new(r.x + lw, r.y, (r.w - lw).max(0.0), r.h));
            }
            Piece::Text(t) => text(scene, cx, t, FontId::UI, m.ui_small, th.fg, r),
            Piece::Strong(t) => text(scene, cx, t, crate::workbench::UI_SEMIBOLD, m.ui_small, th.fg, r),
            Piece::Button(b) => {
                view_kit::paint_secondary_button(scene, cx, &th, &m, r, BUTTONS[*b].1, f.hover == Some(*b));
                if focused && f.focus == b + 4 {
                    view_kit::focus_ring(scene, &th, &m, r, m.px(8.0));
                }
                f.buttons[*b] = r.intersect(clip);
            }
        }
        scene.pop_clip();
    }
    for (i, input) in f.inputs.iter_mut().enumerate() {
        if !(focused && f.focus == i) {
            input.set_focused(false);
        }
    }
}

/// One line of text in `r`, cut with an ellipsis where it does not fit.
fn text(scene: &mut Scene, cx: &mut Cx, t: &str, font: FontId, size: f32, col: ferrum_gfx::Color, r: Rect) {
    let l = view_kit::ellipsize(cx, t, font, size, r.w.max(0.0), col);
    scene.draw_text_line(&l, Point::new(r.x, r.y), r.h);
}

// ------------------------------------------------------------------ input

/// An event for the open form: keys and text while the chat has the keyboard (`keys`), the
/// pointer in its area. True: the form took it.
pub fn event(wb: &mut Workbench, ev: &Event, cx: &mut Cx, keys: bool) -> bool {
    let Some(f) = wb.agent.add_form.as_mut() else { return false };
    match ev {
        Event::MouseDown { button: MouseButton::Left, pos, .. } if f.area.contains(*pos) => {
            if let Some(b) = f.buttons.iter().position(|r| r.contains(*pos)) {
                f.focus = b + 4;
                press(wb, cx, b);
                return true;
            }
            if let Some(i) = f.fields.iter().position(|r| r.contains(*pos)) {
                f.focus = i;
                for (k, input) in f.inputs.iter_mut().enumerate() {
                    input.set_focused(k == i);
                }
                f.inputs[i].event(ev, cx);
            }
            cx.request_redraw();
            true
        }
        Event::MouseDown { .. } => {
            // outside the form: no field keeps the drag
            false
        }
        Event::MouseMove { pos, .. } => {
            let h = f.buttons.iter().position(|r| f.area.contains(*pos) && r.contains(*pos));
            if h != f.hover {
                f.hover = h;
                cx.request_redraw();
            }
            if f.focus < 4 {
                f.inputs[f.focus].event(ev, cx);
            }
            f.area.contains(*pos)
        }
        Event::MouseUp { .. } => {
            if f.focus < 4 {
                f.inputs[f.focus].event(ev, cx);
            }
            false
        }
        Event::MouseLeave => {
            if f.hover.take().is_some() {
                cx.request_redraw();
            }
            false
        }
        Event::Scroll { delta, pos, .. } if f.area.contains(*pos) => {
            let max = (f.content_h - f.view_h).max(0.0);
            let s = (f.scroll + delta.y).clamp(0.0, max);
            if s != f.scroll {
                f.scroll = s;
                cx.request_redraw();
            }
            true
        }
        Event::KeyDown { key, mods, .. } if keys => {
            match key {
                Key::Tab => {
                    f.focus = if mods.shift { (f.focus + STOPS - 1) % STOPS } else { (f.focus + 1) % STOPS };
                    cx.request_redraw();
                    return true;
                }
                Key::Escape => {
                    close(wb);
                    cx.request_redraw();
                    return true;
                }
                Key::Enter if !mods.has_command_mods() => {
                    let b = if f.focus < 4 { 1 } else { f.focus - 4 };
                    press(wb, cx, b);
                    return true;
                }
                Key::Char(' ') if f.focus >= 4 => {
                    let b = f.focus - 4;
                    press(wb, cx, b);
                    return true;
                }
                _ => {}
            }
            if f.focus < 4 {
                f.inputs[f.focus].set_focused(true);
                let r = f.inputs[f.focus].event(ev, cx);
                if r.changed {
                    f.errors[f.focus] = None;
                    wb.agent.chat_dirty = true;
                }
            }
            true
        }
        Event::TextInput(_) | Event::ImePreedit { .. } if keys => {
            if f.focus < 4 {
                f.inputs[f.focus].set_focused(true);
                let r = f.inputs[f.focus].event(ev, cx);
                if r.changed {
                    f.errors[f.focus] = None;
                    wb.agent.chat_dirty = true;
                }
            }
            true
        }
        _ => false,
    }
}

// ------------------------------------------------------------------ dump

/// `/chat/addTerminalAgent`: the open form (null when closed). The fields' values and the
/// preview are the only places that hold what was typed.
pub fn dump(wb: &Workbench) -> Value {
    let Some(f) = wb.agent.add_form.as_ref() else { return Value::Null };
    let rect = |r: Rect| json!([r.x, r.y, r.w, r.h]);
    let (starts, continues) = preview(f);
    let focus = if f.focus < 4 { FIELDS[f.focus].0 } else { BUTTONS[f.focus - 4].0 };
    json!({
        "open": true,
        "title": TITLE,
        "rect": rect(f.area),
        "focus": focus,
        "fields": (0..4).map(|i| json!({"id": FIELDS[i].0, "label": FIELDS[i].1, "hint": FIELDS[i].2, "value": f.inputs[i].text(), "error": f.errors[i], "rect": rect(f.fields[i])})).collect::<Vec<_>>(),
        "preview": {"starts": starts, "continues": continues},
        "statement": STATEMENT,
        "notices": NOTICES,
        "keyWarning": KEY_WARNING,
        "settingsLine": SETTINGS_LINE,
        "error": f.error,
        "buttons": (0..3).map(|b| json!({"id": BUTTONS[b].0, "label": BUTTONS[b].1, "rect": rect(f.buttons[b])})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_preview_shows_the_exact_list() {
        let mut f = Form::new();
        f.inputs[1].set_text("gemini");
        f.inputs[2].set_text("--model \"a b\" \"\"");
        assert_eq!(preview(&f), (Some("gemini --model [a b] []".into()), None));
        f.inputs[1].set_text("sh -c touch");
        f.inputs[3].set_text("--resume");
        assert_eq!(preview(&f).1.as_deref(), Some("[sh -c touch] --resume"));
        // hidden characters are shown, never kept
        f.inputs[1].set_text("ev\u{202e}il");
        f.inputs[2].set_text("");
        assert_eq!(preview(&f).0.as_deref(), Some("ev\\u{202e}il"));
        // no list while a field does not split
        f.inputs[2].set_text("--model \"a b");
        f.inputs[3].set_text("\"--resume");
        assert_eq!(preview(&f), (None, None));
    }

    /// Closing wipes the fields: text, undo steps.
    #[test]
    fn a_closed_form_wipes_its_fields() {
        let mut f = Form::new();
        for (k, i) in f.inputs.iter_mut().enumerate() {
            i.insert(&format!("zq7canary{k}"));
        }
        f.errors[0] = Some("x".into());
        f.wipe();
        for i in &mut f.inputs {
            assert_eq!(i.text(), "");
            assert!(!i.undo(), "no undo step is left");
            assert_eq!(i.text(), "");
        }
        assert!(f.errors.iter().all(Option::is_none));
    }

    /// Only a regular file is read; a FIFO is never opened.
    #[cfg(unix)]
    #[test]
    fn only_a_regular_settings_file_is_read() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("settings.json");
        std::fs::write(&file, "{}\n").unwrap();
        assert_eq!(small_file_text(&file).as_deref(), Some("{}\n"));
        let fifo = d.path().join("fifo.json");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
        assert!(made.success());
        // (opening it for reading would block: the check must say no first)
        assert_eq!(small_file_text(&fifo), None);
        assert_eq!(small_file_text(d.path()), None, "a folder");
        assert_eq!(small_file_text(&d.path().join("none")), None);
    }

    #[test]
    fn the_reasons_are_worded_under_their_field() {
        assert_eq!(worded(NAME_FORMAT_REASON, ""), (Some(0), NAME_LENGTH.into()));
        assert_eq!(worded(NAME_FORMAT_REASON, "Gem*"), (Some(0), NAME_CHARS.into()));
        assert_eq!(worded(NAME_RESERVED_REASON, "codex"), (Some(0), NAME_RESERVED.into()));
        assert_eq!(worded(NAME_TAKEN_REASON, "x"), (Some(0), NAME_TAKEN.into()));
        assert_eq!(worded("command must be 1 to 1024 bytes without a NUL character.", "x").0, Some(1));
        assert_eq!(worded("Argument 2 of resumeArgs is not a string.", "x").0, Some(3));
        assert_eq!(worded("Argument 2 of args is not a string.", "x").0, Some(2));
        assert_eq!(worded("args and resumeArgs together hold more than 8192 bytes.", "x"), (Some(2), "Arguments and Arguments to continue together hold more than 8192 bytes.".into()));
        // the fields as the form labels them
        assert_eq!(worded("args holds more than 64 arguments.", "x"), (Some(2), "Arguments holds more than 64 arguments.".into()));
        assert_eq!(worded("resumeArgs holds more than 64 arguments.", "x"), (Some(3), "Arguments to continue holds more than 64 arguments.".into()));
        assert_eq!(worded("Argument 2 of resumeArgs is not a string.", "x"), (Some(3), "Argument 2 of Arguments to continue is not a string.".into()));
    }
}
