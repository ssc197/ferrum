# ferrum (application crate)

The Ferrum workbench and editor. `src/main.rs` is a thin CLI over the library in
`src/lib.rs`, so every type below is reachable as `ferrum::...` from tests.

```
ferrum [PATH[:LINE[:COL]]...]                 # window; a folder arg becomes the workspace
ferrum --screenshot out.png [--size WxH] [--scale S] [--script FILE] [--no-render] [PATHS...]
```

Environment: `FERRUM_CONFIG_DIR` (default `~/.config/ferrum`: `settings.json`,
`keybindings.json`, `themes/*.json`, `state.json`, `ui-state.json`), `FERRUM_STATE_DIR`
(crash-recovery journals; default `$FERRUM_CONFIG_DIR/state` when that is set, else
`~/.local/state/ferrum` / `%LOCALAPPDATA%\ferrum`), `FERRUM_LOG`
(`error|warn|info|debug|trace`), `FERRUM_LOG_STARTUP=1` (print first-frame time and typing
latency to stderr), `FERRUM_EXIT_AFTER=<secs>` (quit after N seconds; for measurements).

## Module map

| Path | What |
|---|---|
| `workbench/mod.rs` | `Workbench` (all state), `Metrics` (zoom-scaled sizes), settings, `run_command` / `run_command_from`, `context()`, `edit_active` (typing), modal queue (`show_modal`), wake handling |
| `workbench/edit.rs` | The single edit path `apply_edits` / `notify_edit`, `EditError`, `UndoGroup`, bus hooks (`subscribe`, `publish`, `flush_doc_events`), atomic snapshots (`snapshot_doc` / `commit_doc` / `restore_doc`) |
| `workbench/history.rs` | Op-log surfaces: `EditOrigin` -> `Author`, `with_edit_context`, `history_move` (undo-tree moves of the active editor), `revert_group_everywhere`, "Undo: Show Branches", "Developer: Inspect Edit Attribution", dump-state helpers |
| `workbench/input.rs` | Event routing: modal > menus > quick input > overlays > keybindings > focused part; mouse, sashes, drags; flushes the event bus after every dispatch |
| `workbench/paint.rs` | Layout (`Layout`) and chrome painting (title/menu bar, activity bar, sidebar, groups, panel, status bar, popups) |
| `workbench/files.rs` | Save pipeline (`save_doc` + `SaveKind`), close / folder-switch / quit flows, Save As merge, file move / delete rebinding, split groups, session save/restore |
| `lsp/limits.rs`, `lsp/supervision.rs` | Language-server resource limits from settings (live) and everything the user sees about them (status badges, toasts, tooltip, menus, commands); see "Language-server resource supervision" |
| `trust.rs` | Workspace trust service (decision store, restricted settings keys, prompt, status item) |
| `host/` | The window's host (`Host::Local` / `Host::Remote`): `mod.rs` connection manager + WSL bootstrap, `connect.rs` SSH / container bootstrap and the ssh sign-in terminal, `hosts.rs` Connect to Host / Add New SSH Host / Attach to Running Container / Recent Remotes, `ui.rs` remote indicator + menu, `launch.rs` `--remote` / `--folder-uri` |
| `workbench/views.rs` | `SidebarView`, `PanelView`, `ViewHost`, `FileDecorationProvider` |
| `editor/` | `EditorView` (selections, scroll, mouse), `layout.rs` (tabs, long lines, wrapped rows, x mapping), `paint.rs` (per visual row), `find.rs` (find/replace widget; a document over 16 MB is searched whole on a worker, matches streamed, progress in the count), `ext.rs` (extension seam), `display.rs` (display map: folds + word wrap, incremental / progressive), `wrap.rs` (VS Code's line breaker), `nav.rs` (visual Up / Down / Home / End, offset <-> screen point), `fold.rs` (fold ranges: indentation + region markers, LSP replies; collapsed folds), `minimap.rs` (row colour runs, band images, slider) |
| `workbench/folding.rs` | Per-document fold ranges (worker thread / language server, on demand), fold commands, chevron / `⋯` clicks, fold persistence in `state.json` |
| `docs/` | `DocStore` / `Document` (shared by all views of a file; file or virtual), background load/save, `bus.rs` (document event bus), `syntax.rs` (per-document parse thread), `diff.rs` (recovers `TextEdit`s, minimal replacements) |
| `commands/` | `CommandRegistry` + built-in workbench / editor commands |
| `keymap/` | VS Code default keybindings, chords, `when` evaluator, user `keybindings.json` |
| `quick_input/` | Palette, quick open, go to line, theme / language pickers, `open_pick`, `open_prompt`, `QuickMode::Path` (the built-in file dialog) |
| `dialogs/` | File > Open Folder / Open File / Save As through the system dialog service (`ferrum_platform::dialog`), start folder, answer validation and routing, Save As double-confirmation rule; `simple.rs` is the built-in dialog (fallback, or `files.simpleDialog.enable`) |
| `explorer.rs`, `output.rs`, `tabs.rs`, `statusbar.rs`, `menu.rs`, `modal.rs`, `notify.rs` | the respective UI parts |
| `tooltip.rs` | Hover tooltips (see "Tooltips") |
| `view_kit.rs`, `brand.rs`, `filemark.rs` | The Forge look: panels, popup box and shadow, focus ring, switch, segmented control; the logo mark; file-type marks |
| `workbench/welcome.rs`, `workbench/breadcrumbs.rs`, `workbench/pane.rs`, `settings_ui/` | Welcome page; breadcrumbs row; non-editor tabs (`EditorPane`) and the Settings editor |
| `workbench/chrome_focus.rs` | Keyboard focus for the title bar, activity bar and status bar (F6 / Shift+F6) |
| `terminal/powerline.rs` | Powerline separators drawn to fill the cell |
| `script.rs` | scripted headless mode (screenshots, `dump-state`, assertions) |

## Seams

### Add a command (and keybinding)
```rust
use ferrum::commands::Command;
wb.commands.register(
    Command::new("search.action.openNewEditor", "Open New Search Editor", |wb, cx, args| { /* ... */ })
        .category("Search"),          // palette shows "Search: Open New Search Editor"
);
wb.keymap.add("ctrl+shift+j", "search.action.openNewEditor", "searchViewletFocus", serde_json::Value::Null, false);
```
Registering an id twice is a bug (debug assertion + error log); replacing a built-in on
purpose is `wb.commands.override_command(..)`. Handlers are `Fn(&mut Workbench, &mut Cx, &serde_json::Value)`. Default bindings live in
`keymap/defaults.rs` (keys, command, when); later entries win, user bindings win over
defaults, `-command` entries remove. Built-ins are registered in
`commands/{workbench,editor}_cmds.rs`. Use `.hidden()` to keep a command out of the palette.

**Provenance.** `wb.run_command(cx, id, args)` runs on behalf of the user (keys, palette,
menus, scripted `cmd`). Anything an external party asks for (LSP code-action / completion
`Command`s, code lens, `workspace/executeCommand` round trips) must use
`wb.run_command_from(cx, id, args, Provenance::External)`, which only runs ids on
`commands::EXTERNAL_ALLOWLIST` (pure UI: trigger suggest / parameter hints / hover /
references / definition). The LSP sends every other server command back with
`workspace/executeCommand` if the server advertises it, else ignores it (logged).
**Test-only commands** (`Command::new(..).test_only()`: `workbench.trust.set`,
`search.action.replaceAllNoConfirm`, `search.action.replaceSelected`,
`workbench.test.caretBlink {"enabled", "idleMs"}`, `workbench.test.revertGroup {"author":
"tool:lsp.rename"} | {"group": "<replica hex>:<counter>"}` — reverts that group in every open
document, all or nothing, result in `/history/lastRevert`; `workbench.test.setUndoBudget
{"bytes": N}` — the undo budget of every open document) are registered only in scripted test
mode (`--script`), never in a normal window, and are never externally allowed.

**Terminal focus.** While the terminal has focus only commands on `terminal::DEFAULT_COMMANDS_TO_SKIP_SHELL`
(plus every `workbench.action.terminal.*`, plus the `terminal.integrated.commandsToSkipShell` setting; `-id`
removes one) are handled by the workbench; every other chord (escape, f4, ctrl+t, ctrl+w, alt+arrows ...) goes
to the pty. `keymap::tests::self_check` fails when two default bindings with overlapping `when`
contexts bind one chord to different commands (deliberate overrides are listed there with a reason).

`when` keys provided by the workbench: `editorFocus`, `editorTextFocus`, `textInputFocus`,
`inputFocus`, `findWidgetVisible`, `findInputFocussed`, `replaceInputFocussed`,
`editorHasSelection`, `editorHasMultipleSelections`, `editorReadonly`, `editorLangId` /
`resourceLangId` (strings), `resourceFilename`, `resourceExtname`, `sideBarFocus`,
`sideBarVisible`, `panelFocus`, `panelVisible`, `terminalFocus` (panel focused and active
panel id is `terminal`), `inQuickOpen`, `listFocus` / `filesExplorerFocus` (explorer),
`multipleEditorGroups`, `notificationToastsVisible`, `modalOpen`, `menuOpen`.
Views, overlays and extensions add their own keys via `context_keys` (e.g. the completion
overlay should set `suggestWidgetVisible`).

### Add a sidebar view (Search, Source Control)
Implement `ferrum::workbench::views::SidebarView` in a new file (see `explorer.rs`):
`id`, `title`, `icon` (an `icons::Icon`; add a vector glyph there if needed), `paint(wb,
scene, cx, rect, focused)`, `event(wb, ev, cx, rect) -> bool`, optional `on_focus`,
`context_keys`, `on_wake` (poll your background service; return true to redraw), `badge`,
`dump_state`, `as_any_mut`. Then add one line in `Workbench::register_builtin_views`:
```rust
self.register_sidebar_view(Box::new(crate::search_view::SearchView::new()));
```
Use the ids `workbench.view.search` / `workbench.view.scm`: the activity bar already shows
placeholders for them and `ctrl+shift+f` / `ctrl+shift+g` (`workbench.view.search`,
`workbench.view.scm`) switch to a registered view with that id. From commands, reach a
concrete view with `views::with_sidebar_of::<MyView, _>(wb, ID, |v, wb| ...)`. Views run
"taken out" of the workbench, so they get `&mut Workbench`.

### Secondary Side Bar (Chat, Review)
`wb.aux` is a second `ViewHost<dyn SidebarView>` on the right (VS Code's auxiliary bar):
`wb.register_aux_view(Box::new(v))`, `views::with_aux` / `with_aux_of`, `wb.focus_aux(cx)`,
`Focus::Aux`, layout `Layout::{aux, aux_content, aux_sash}` (resizable; width and visibility
saved per workspace in `ui-state.json`), commands `workbench.action.toggleAuxiliaryBar`
(`ctrl+alt+b`) / `workbench.action.focusAuxiliaryBar`, `when` keys `auxiliaryBarVisible`,
`auxiliaryBarFocus`. An aux view paints its own title row above its content rect.
The chat is hidden on a first start and in every folder without a saved layout (VS Code's
per-workspace layout); its state is remembered per folder, and the empty window keeps its
own last state. The chat's title row ends with VS Code's "Hide Secondary Side Bar" (x);
"Chat: Hide Chat" (`workbench.action.chat.close`) does the same. Hidden, the chat costs no
layout and no paint (`/agent/chatPaints` stays put, `/agent/chatSkipped` counts what it
skipped) and no wakes.

### Title bar controls
At the right end of the title bar, like VS Code with `workbench.layoutControl.enabled`
(default true; false drops the three toggles) and type "icons": the Chat button
(`workbench.action.chat.toggle`, codicon `comment-discussion`), then Toggle Primary Side
Bar (Ctrl+B), Toggle Panel (Ctrl+J), Toggle Secondary Side Bar (Ctrl+Alt+B), whose codicon
(`layout-sidebar-left` / `layout-panel` / `layout-sidebar-right`, `-off` when hidden) shows
the part filled while it is visible. 22 px buttons, 4 px apart, `toolbar.hoverBackground`
on hover, tooltips through the tooltip system ("Toggle Chat (Ctrl+Alt+I)", ...); a hover
changes only the button's tiles. `Workbench::title_controls` gives the rects (`Hit::TitleChat`,
`Hit::TitleLayout(0..3)`); `dump-state` shows them under `/titleBar`. A permission or
question card, or a routine waiting for approval, that arrives while the chat is hidden
badges the Chat button (`agent::note_attention`; the toast with "Show" stays); showing the
chat clears it; nothing is answered while it is hidden.

### AI agents (`agent/`)
What Ferrum does and does not do with an agent (also behind the chat's "Learn more"):
With Claude Code and Codex, Ferrum starts the agent you installed with your own login, in
this folder, and relays its questions to you. The agent reads files, writes files and runs
commands itself, with your user's permissions, anywhere your account can reach; Ferrum
cannot confine it to this folder (Codex's own sandbox does limit it in its Read-only, Ask
and Auto-edit modes). A permission card is the agent asking: allowing lets it act, denying
relies on the agent honouring the answer. A project can ship its own agent
configuration (CLAUDE.md, .claude/, .mcp.json, AGENTS.md, .codex/): Ferrum shows what it
found before every start of the agent. Claude Code through Ferrum's bridge starts without
the project's settings, MCP servers and hooks (where the installed claude supports those
switches); its instruction files may still be read, and Codex still reads AGENTS.md and,
once it trusts the project, parts of .codex/config.toml: open agents only in repositories
whose configuration you have read. Ferrum observes the files the agent changes in this folder and lets you
review and revert them in the editor; it cannot see changes outside the folder, cannot undo
commands, and reverting changes the editor buffers until you save. Ferrum stores no key.
What you type and attach, plus whatever the agent reads, goes to the agent's provider.

Claude Code: Ferrum runs Claude Code, meaning it starts your own, unmodified `claude` with
your own sign-in (`claude` then `/login`, or `claude auth login`) and talks to it through
Claude Code's stream-JSON mode with a translator built into Ferrum (`ferrum-agent`
`bridge::claude`); no Node.js, no adapter download. Ferrum never handles credentials and
carries no Claude or Anthropic branding in its name or UI chrome. By default the folder's
`.claude/settings*.json`, `.mcp.json` and all hooks are not loaded; your own User and Local
MCP servers are (passed with `--mcp-config`), and a project MCP server loads once you turn
it on for the folder in the Agent Customizations view; user settings
`ferrum.agent.claude.projectSettings: true` loads them, and
`ferrum.agent.claude.transport: "acp-adapter"` (hidden fallback) uses the Node adapter
`claude-agent-acp` instead.

Modes (`agent/modes.rs`): the chat's mode picker offers Claude
Code's Ask, Auto-edit, Auto (Claude Code's auto mode: its safety check approves what it
judges safe and asks about the rest; a one-time confirmation, remembered as the user
setting `ferrum.agent.autoModeAccepted`) and Plan, and Codex's Read-only, Ask, Auto-edit
and Auto (sandboxed) (never asks, inside its workspace sandbox, no network). New chats
start in the user setting `ferrum.agent.claude.defaultMode` / `ferrum.agent.codex.defaultMode`
(default `ask`) unless **Agent: Set Default Mode for This Folder...** set one for the folder
(kept in Ferrum's own state, never in the workspace). A permission card for an edit in Ask
also offers "Allow Edits This Session" (Auto-edit) and, for Claude Code, "Switch to Auto".
The status item turns the warning colour in Auto / Auto-edit. A mode the agent reports
that you did not choose (bypass permissions, don't ask, auto without your choice) is still
a DANGER: Ferrum asks for Ask back and holds prompts. Bypass permissions is not offered.
Inline chat (Ctrl+I) always uses the restrictive mode.

Sending while the agent works (`agent/send.rs`): Enter queues the
message (a bubble with Edit, Remove, Send Now); queued messages go one by one as each turn
ends normally, and wait (saying why) after an error or Stop. Send Now / Ctrl+Enter steers
the message into the running turn (Claude Code: `priority: "next"`; Codex: `turn/steer`),
or, for an agent without steering, stops the turn and sends it right after.

Attaching (`agent/attach.rs`): drag files and folders from the
Explorer (Ctrl+click selects several) or drop them from the system's file manager onto the
chat; paste an image with Ctrl+V or drop an image file (PNG, JPEG, GIF, WebP, up to 5 MB,
kept in memory only). Files that look like secrets are refused; files outside the folder
are marked; in a WSL window `\\wsl.localhost\<distro>\…` paths become the distribution's.

Agent Customizations (Activity Bar, `workbench.view.agentCustomizations`, `agent/customize/`):
MCP servers, skills, plugins, commands, subagents, hooks and
instruction files of Claude Code and Codex in every scope (User, Local, Project) with the
state Ferrum computes for its own launch (Active; Off with the exact reason; Disabled by
you; Error) and the actions a developer needs without editing a config file:
MCP: Add Server... (paste a command, URL, `claude mcp add` line or JSON; Test runs the
`initialize` + `tools/list` handshake; Save to User / Local through `claude mcp add-json -`,
to the team's `.mcp.json` through the editor with secrets as `${VAR}` references), Turn On
for This Project (one project server, bound to its definition hash, passed with
`--mcp-config` while `--strict-mcp-config` and the other limits stay), New Skill / Command
/ Subagent, plugins and marketplaces through `claude plugin`, Open Configuration at the
exact line (`~/.claude.json` read-only), `/` suggestions in the chat. Every Claude Code
item has an inline ON / OFF switch and Enable / Disable (everywhere or for this project),
Edit... (the MCP form writes back to where the server is defined keeping fields it does not
show; hook and skill / command / subagent forms write the settings file or frontmatter
through the editor) and Update where it applies (plugins: an Update button from the
marketplace copy, Update All, Check for Updates; npx / uvx servers: Use Latest / Pin
Version). Switches reach Claude Code through Ferrum's launch (`--settings` in a private
file: `skillOverrides`, `permissions.deny Agent(name)`, `enabledPlugins`, and exactly the
hooks you turned on, each bound to its definition and confirmed with its command), MCP and
skill switches also live in running chats (`mcp_set_servers`, `apply_flag_settings`).
Choices are the USER setting `ferrum.agent.mcp` (`enabled`, `disabled`, `userHooks`,
`folders.<folder>`), part of the project-configuration gate's key; a master switch turns
off all project customizations of a folder. Restricted Mode: read-only, no process.
Output channels "Agent Customizations" and "Agent Plugins" show every command line.
"Load this project's instructions (CLAUDE.md, rules) — without its settings, hooks or MCP
servers" (a switch under the master switch, on by default in a trusted folder; off:
`folders.<folder>.noInstructions`): Ferrum assembles the folder's `CLAUDE.md`,
`.claude/CLAUDE.md`, `.claude/rules/**/*.md`, `CLAUDE.local.md` and their `@imports`
inside the folder and passes them with `--append-system-prompt-file` (a private file),
because the safe launch's `--setting-sources user` keeps Claude Code from reading them;
the gate dialog says "Loads: CLAUDE.md (instructions)". Codex reads `AGENTS.md` itself.

Context handoff (`agent/handoff.rs`, `ferrum_agent::handoff`): the
chat header shows the context meter (used / window and %, as the agent reported it at the
end of a turn). "Start Fresh with Handoff" (title action, `workbench.action.chat.handoff`)
asks the agent ONE notes request in Plan / Read-only mode at a turn boundary, writes a
Markdown document (Facts from Ferrum's records + the agent's Notes, at most 300 words,
secrets masked) into Ferrum's state folder (0600) and opens it; Continue in New Session
sends it as the first message of a new chat; the old chat stays read-only in the history.
User settings `ferrum.agent.handoff.auto` (off | 30-95: offer it at that percentage) and
`ferrum.agent.handoff.confirm` (default true; false starts it without asking).

Chat history (`agent/history.rs`): "Chat: Show Chats..." (the
chat's clock icon) lists the folder's past chats from Claude Code's own store
(`ferrum_agent::history::claude`, bounded, read-only), Codex's `thread/list` (while Codex
runs) and Ferrum's index (`<state dir>/chat-history.json`, 0600), grouped Today / Yesterday
/ Last 7 days / Older; a picked chat shows its transcript and resumes with the next message
(`session/resume`: `claude --resume <id>` with the limits and the gate, Codex
`thread/resume`); the open chat is shown again after a restart without starting anything;
Rename Chat..., Delete Chat from History..., Clear Chat History.... State:
`wb.agent.history`.

Terminal agents (`agent/termchat/`, `mark.rs`, `terminal/surface.rs`):
a command-line program named in the USER setting `ferrum.agent.terminalAgents` (a list of at
most 32 `{id, name, command, args, resumeArgs, env, icon, bell}`; never read from a workspace
file, and read only while the feature Terminal agents, `ferrum.features.terminalAgents`, and
Agents are on) runs as a chat whose body is a terminal. State: `wb.agent.term`; dump-state
`/agent/terminal`. Commands: `workbench.action.chat.addTerminalAgent` ("Chat: Add Terminal
Agent..."), `.manageTerminalAgents` (opens `settings.json` at the key), `.terminal.startAgain`,
`.terminal.stop` (all `terminalAgents`), and `workbench.action.chat.filterHistoryByAgent`
(`agents`: History filtered by agent). A start passes `agent::unavailable`, the first-run dialog
(`termchat::confirm`), the folder's gate and a folder snapshot for Review, and runs only what the
dialog showed. The user setting `ferrum.agent.vendorLogos` (default true) chooses the vendors'
logos or Ferrum's drawn marks for Claude Code and Codex. Tests use the fake
`ferrum-fake-term-agent` through `tests/term_env/`, never a real agent.

Routines (`routines/`): the ROUTINES, CODEX CLOUD TASKS and CLAUDE
CODE (CLAUDE.AI) sections of the same view (the two cloud sections only when the user
settings `ferrum.routines.codexCloud.enabled` / `ferrum.routines.claudeCloud.enabled` turn
them on and they have something to show: `cloud_ui::codex_visible`, `cloud_ui::claude_vis`;
commands "Routines: Show Codex Cloud Tasks" / "Routines: Show Claude Code Routines") (`routines/view.rs`, rows painted into
`CustomView` as `Row::R`), the Quick Input editor and time editor (`routines/editor.rs`), the
scheduler (`routines/mod.rs`: one wall-clock timer on its own thread,
`ferrum_platform::walltimer`; the plan is `ferrum_agent::routines::plan`), runs as child
processes `ferrum --run-routine <id>` (`routines/headless.rs`, also the OS scheduler's entry
point; the rules are `ferrum_agent::routines::run`), OS registrations
(`ferrum_agent::routines::ossched`), Codex Cloud / the Claude listing / WSL runs
(`routines/cloud_ui.rs`), and runs in Review (`routines/review_ext.rs`,
`ReviewState::external`). State: `wb.agent.custom.routines`; storage: `<config>/routines/`.
Test seams: `FERRUM_ROUTINES_NOW` (a fixed clock, Unix ms; the timer is then armed but not
waited for), `TZ`, `FERRUM_ROUTINES_OS_LOG` (OS-scheduler commands are logged, not run),
the hidden command `routines.test.put` (a routine as JSON).

The service
is `wb.agent` (`agent::AgentService`); `agent/guard.rs` holds the project-configuration
gate (a fresh bounded scan, SHA-256 keyed, before every start of an agent process; the
same `project_config::SpawnGate` goes to the bridges as `BridgeOptions::gate`, and the
Claude seam checks it right before EVERY `claude` it starts: second chat, inline session,
LRU re-open, restart after an exit; the Claude ACP adapter's `session/new` waits for it in
`guard::new_session`) and the per-turn folder snapshots; `ferrum_agent::command_class` classifies commands,
`ferrum_agent::contain` keeps the agent tree contained beyond the reaper (cgroup v2 where
delegated, else the sampled tree). Lifecycle hooks (keep them): `agent::stop_all` on
folder switch / host switch (`workbench/files.rs`), `agent::trust_changed` in
`trust_changed`, `agent::begin_shutdown` / `finish_shutdown` in `shutdown_services`; the
`ferrum` binary's `--ferrum-agent-reaper` mode (`main.rs`) is the Linux agent supervisor.
Rules for agent code: never answer a permission by index (`Choice` identities and the
prompt's content signature), never run a probe or start an agent while
`agent::unavailable_reason` is `Some`, never show agent text without `policy::reveal` /
`reveal_text`, never link or preload an agent path without `may_show` + a regular-file
check. Hooks in
the workbench: `agent::on_wake` (polls the agents, reports visible changes),
`agent::attribution::fs_events` (watcher events, before the store reloads),
`agent::reload_context` / `attribution::after_reload` around `apply_disk_text` (an agent's
disk write becomes the agent's edit in its turn group), `attribution::external_conflict`,
`follow::group_press` / `user_interacted` (pause following), `follow::paint_group_chrome`
(tab badges, follow bar), `agent::context_keys` (`inlineChatVisible`,
`inlineChatHasProposal`, `inlineChatHasProvider`, `chatIsRunning`; the chat view adds
`chatFocus`, `chatInputFocus`). Settings `ferrum.agent.*` are user-layer only. Codex runs as
`codex app-server` through the built-in bridge (`ferrum_agent::bridge`, no Node.js; detection
finds `codex` / `codex.exe` by the program policy); the hidden user setting
`ferrum.agent.codex.transport: "acp-adapter"` (default `"native"`) falls back to the Node
adapter `codex-acp`. Dump-state
`/agent` (`avail`, `availKind`, `conns[].{transcript,turns,mode,configOptions,usage,plan,
stats}`, `cards`, `extras`, `attribution`, `follow`, `review`, `inline`, `catchup`,
`chatFrames`, `agentThreads`, `view`), `/auxVisible`, `/auxWidth`; cards carry `checked` /
`reported` (the two sections), `kinds`, `toolCall`, `diff`, `diffSource` (`ferrum` /
`agent` / `none`); `conns[].held` (a prompt held because the asking mode was refused);
`conns[].turns[].{scanned,unannounced}` (the folder comparison of the turn); `review.
{unannounced,created}`. Test-only command
`agent.test.answer {"id", "option"}`. Script step `bench-type-busy N gap_ms` (typing latency
with pending wakes handled first; per key the UI thread's CPU per phase: wake, key event,
paint, of it the editor, the chat and the chat's layout work, and with rendering on the
software renderer and the tiles it repainted; `agent::perf`). Typing while an agent streams:
a key's frame never lays out chat text (the chat view shows its last layout); streamed text
is laid out in the chat's own frames (`agent::chat_frame_due`: at most every 50 ms, after
150 ms without a key, at least once a second, 4 ms thread-CPU budget each; a new permission
card at once) by `agent::chat_layout::MdLayout` (prefix-stable units, equal to a one-shot
layout for any delta chunking). Dump-state `/agent/{chatBehind,chatCatchUpMs,rssKb,gate}`.
First run, sign-in, the configuration dialog's short form and the chat's send state
`agent/welcome.rs` decides what the chat shows instead of the
transcript (`welcome::screen`: the agent list while `ferrum.agent.defaultAgent` is unset, an
agent's sign-in / install / unusable step, or why agents cannot run here) and runs the
agent's OWN sign-in command (`registry::setup`) through `terminal::run_task` (a tab that
runs one program directly; its exit arrives in `wb.agent.task_exits` on the wake that
brings it). `agent/send.rs` is the one place a message on its way lives
(`wb.agent.send`): every site that moves or fails it reports an `Event` (`send::on` /
`on_agent`), a failure returns it to the input box (`Outbox::restore`, taken by the chat
view), and `send::reconcile` (every agent wake) restores a message nothing works on. Rules
when you add a path that can fail between Send and the prompt: report the event, never keep
the text in a slot of your own, never show "busy" as an error. A dialog with a long body
uses `Modal::with_summary` (bullets, a footer, "Show Details"; expanding re-arms the guard).
Dump-state `/agent/{send,welcome,intro,unsupported,unavailableKind}`, `/modal/{summary,
focusOnDetailsToggle}`; test-only command `agent.test.welcome {"do", "agent"}`.
Measurements: `tests/agent_typing.rs` (software renderer, one raster thread). Tests: `tests/agent_{chat,follow,review,inline,energy,security,ux}.rs`
with `ferrum-fake-acp-agent` (the `ferrum-agent` fake, built here too) as a user-settings
custom agent; screenshots `FERRUM_SHOTS=dir cargo test -p ferrum --test agent_shots -- --ignored`.

### Add a panel view (Terminal, Problems)
Implement `PanelView` and `self.register_panel_view(Box::new(...))`. Registering with id
`terminal` replaces the placeholder (`workbench.action.terminal.toggleTerminal` / ctrl+\`
already toggles the panel to the view with id `terminal`; the Problems command expects
`workbench.panel.markers`). Keys reach the panel view when `wb.focus == Focus::Panel` and
no keybinding matched (check `terminalFocus` in your bindings' `when`).

### Tooltips
`tooltip.rs` is the one hover widget (VS Code's workbench hover): editor tabs (the full path on the
document's host, e.g. the Linux path in a WSL window; `Untitled-1`), tab close ("Close (Ctrl+F4)")
and Split Editor buttons, Activity Bar icons ("Explorer (Ctrl+Shift+E)"), Manage, status bar items
(`StatusItem::tooltip`; shown above the item), the side bar's "Views and More Actions...", the
Explorer's title buttons and every Explorer row (its full path), the panel's maximize / hide buttons.
It appears after `workbench.hover.delay` (default 500 ms) through ONE one-shot timer
(`TIMER_TOOLTIP`) that exists only while the pointer rests on an item with a tooltip. A key press,
click, scroll, resize, the pointer moving to another item / out of the window, or an open menu or
dialog hides it; it never takes focus. Colours: `editorHoverWidget.background`,
`editorHoverWidget.foreground`, `editorHoverWidget.border`. A view gives tooltips for its own items
by implementing `SidebarView::tooltip_at`. The Explorer draws a file / folder icon after the twistie
and ends a name that does not fit with an ellipsis (the decoration letter stays right-aligned).
`dump-state` has `/tooltip` (`shown`, `target`, `armed`) and the Explorer's `rows` geometry.

### Status bar items
```rust
wb.status.set(StatusItem::new("lsp.status", "rust-analyzer").right(200).command("lsp.showLog"));
wb.status.remove("lsp.status");
```
Higher priority = further left (both sides). Built-in items (branch, Ln/Col, indentation,
encoding, EOL, language, bell) are refreshed in `Workbench::update_builtin_status`.

### Notifications
`wb.notify(Level::Error | Level::Warning | Level::Info, "message")` shows a toast (bottom
right, auto-dismissed) and logs it (visible in the Output panel).

Toasts with identity and buttons: `wb.toasts.push_keyed(key, level, message, actions, sticky)`
shows THE toast with `key` (a second call with the same key updates it in place: same slot, no
stacking; identical content only renews the expiry), `actions` are buttons
(`ToastAction::new(label, command_id, args)`; the first is drawn primary, pressing one dismisses
the toast and runs the command), `sticky` keeps it until dismissed (it is evicted last when more
than four are showing, and never expires). `wb.toasts.dismiss_key(key)` removes it. Layout is the
pure `Notifications::layout(area, metrics)`, shared by paint, mouse hit-testing and scripted tests.

### Document event bus (LSP sync, git gutter, anything that mirrors documents)
Implement `ferrum::docs::bus::DocSubscriber` and `wb.subscribe(Rc::new(sub))`:
```rust
fn on_event(&self, docs: &DocStore, ev: &DocEvent) -> bool   // false = busy, retry later
```
`DocEvent::{Opened(id), Changed(Rc<DocChange>), Saved(id), Closed { doc, path },
Renamed { doc, old, new }, Deleted { doc, path }}`. `DocChange { doc, edits, version, origin }`:
sequential `TextEdit`s in application order (tree-sitter points, pre-edit LSP UTF-16
positions, `new_text`; feed them to `didChange`), `version` = `Buffer::version()` after
them, `origin: EditOrigin::{User, Command, Lsp, Search, Scm, SaveHook, Reload, Virtual}`.
Subscribers live outside `wb.extensions`, so delivery never depends on who holds the
extension list (the old "empty during `on_wake`" hole is gone). Events are delivered
synchronously when possible; a subscriber whose state is borrowed further up the stack
returns `false` and keeps its queue (in order) until the next flush — the workbench flushes
after every input event, wake, timer and command. Use `version` to skip changes already
contained in a resync (the LSP records the buffer version of each didOpen). Renamed means
"close the old URI, open the new one"; Deleted keeps the document open.

### Editor extensions (LSP diagnostics, git gutter)
Implement `ferrum::editor::ext::EditorExtension` and `wb.add_extension(Box::new(ext))`
(decorations and polling only; document lifecycle comes from the bus above):
- `gutter(doc, rows, out)` -> `GutterDecoration { row, lane: Glyph | Change, mark: Bar |
  DeletedMarker | Dot | Icon }` (git bars go in `Change`, diagnostics glyphs in `Glyph`).
- `inline(doc, byte_range, out)` -> `InlineDecoration { range, style: Squiggle | Underline |
  Background | Border }`.
- `overview(doc, out)` -> scrollbar overview-ruler marks.
- `on_wake(wb, cx)` (poll your client), `context_keys`.
Decorations are queried during paint for the visible window only; keep them cheap.

### Overlay widgets (completion list, hover)
Implement `EditorOverlay` (`doc`, `anchor` byte offset, `size`, `paint`, `event`,
`is_closed`, `prefer_above`, `context_keys`) and `wb.show_overlay(Box::new(o))`. Overlays
are painted on a top layer under/above the anchor line of the active view and get key /
text events **before** keybindings while the editor has focus (return true to consume).

### Rows on screen (word wrap, folds)
A view shows visual rows, not buffer lines. Code that places something at a buffer
offset uses `EditorView::point_of(doc, offset, m)` (top-left of the caret cell, window
coordinates) and `line_at_y` / `vrow_at_y` for the reverse; `view.lines` holds one
`LineLayout` per visible row (`row` = line, `sub` = row within it, `vrow`). Never compute
`row * line_height`. Edits reach every view through `Workbench::notify_edit` →
`EditorView::on_edits` (folds move or open, the display map and the minimap's row cache
follow). Settings: `editor.wordWrap`, `editor.wordWrapColumn`, `editor.wrappingIndent`,
`editor.folding`, `editor.foldingStrategy`, `editor.showFoldingControls`,
`editor.foldingHighlight`, `editor.foldingMaximumRegions`, `editor.minimap.{enabled, side,
renderCharacters, maxColumn, scale, showSlider, size}`. Scripted tests: `dump-state` →
`/active/display` (wrap width, visual rows, caret row, rows on screen with their text,
folds, fold lane / ⋯ rects), `/active/minimapState`, `/folding`; `bench-type` prints the UI
thread's CPU time too; `bench-scroll N x y dy` measures scrolling frames.

### Opening files / locations
`wb.open_file(cx, path, OpenOptions { goto: Some((line, col)), preview: false, ..Default::default() })`
(1-based line/column). `wb.goto_line_col(line, col)` moves within the active editor.

### Documents and edits (the single edit path)
`wb.docs` (`DocStore`) holds one `Document` per canonical path (`buffer`, `language`,
`syntax`, `read_only`, disk state, `conflict`, `deleted_on_disk`) — local files, and in a WSL
window remote files (`Document::remote`, the server's canonical path; such a buffer has NO
local path: `Document::path()` is local-only, `Document::host_path()` is the identity, look
documents up with `docs.by_host_path`) — plus virtual documents
(`docs.open_virtual(key, title, read_only_reason)`: no path, never dirty, never saved;
LSP, search, session and reopen-closed skip them; e.g. the SCM diff view, Save's Compare).
Never edit `doc.buffer` directly. Every mutation that is not typing in the focused editor goes
through
```rust
wb.apply_edits(doc, &[(range, text)], origin: EditOrigin, expected_version: Option<u64>, UndoGroup::Separate | Join)
    -> Result<Vec<TextEdit>, EditError>   // NoDocument | NotLoaded | ReadOnly | Stale { expected, actual } | Invalid
wb.replace_text(doc, &rope, origin)       // minimal diff through apply_edits
```
Ranges are byte ranges in the current text (non-overlapping, original coordinates).
**Minimal edits** (`docs::diff::minimize`, applied inside `apply_edits` for every origin but
`User`, so no caller can forget it): what a server / tool sends is reduced to the text that
really changes before it reaches the buffer — a formatter's whole-document replacement
becomes the few lines (and within them the few chars) it changed, so unchanged text keeps
its attribution, earlier groups stay revertable, the op log / undo history grow by the
change, and views' selections map through the small edits (the caret stays on the same
text). The result text is byte-identical. Rule: newline-normalise the new text; trim the
common prefix / suffix; a single-line remainder is char-diffed (Myers, ≤ 256 changed chars,
lines ≤ 4000 chars); a multi-line one is trimmed to whole lines, line-diffed (Myers, ≤ 1000
changed lines), and lines paired within equal-sized changed blocks are char-diffed; past the
line bound equal line counts are paired in order (a reindent), otherwise — or above 16 MiB —
the trimmed replacement is applied as given. Cost model (a piece costs ~150 B of log
whatever its size): a paired block with more than half its lines changed is replaced line
by line (trimmed, no char diff), and as one replacement when over 90% of the changed lines'
bytes differ; pieces split by ≤ 3 equal chars on a line are merged; at most 5000 pieces per
call and 32 per KB of the replacement (merging across the shortest equal runs); the 50 ms
budget is checked every few thousand units of work and, once spent, the rest is emitted as
trimmed per-line / block replacements; no piece boundary inside a grapheme cluster. All of
it runs synchronously on the UI thread (bounded: the budget plus linear passes).
**Attribution** (`ferrum_text::oplog`): each call records its ops
with the author mapped from `origin` (`User` / `Command` -> `Human`, `Lsp` -> `Tool(LspOther)`,
`Search`, `Scm`, `SaveHook`, `Reload`, `Virtual` -> the matching `Tool`) and a fresh `GroupId`;
wrap calls in `wb.with_edit_context(EditContext::new(author, group), |wb| ..)` to choose both —
a workspace edit job uses one group for all its files (`Tool(LspRename)` for rename,
`LspCodeAction`, `LspOther` for `workspace/applyEdit`), formatting is `LspFormat`, completion
edits `LspCompletion`, one Replace All one `Tool(Search)` group. Typing / editor commands are
`Human` with a group per undo transaction; undo / redo ops are authored by whoever pressed
them. `edit_active` relies on `Buffer::begin_capture` being complete (no text diff).
`expected_version` is the `Buffer::version()` the edits were computed against: stale edits
are refused without touching the buffer — surface or ignore the error deliberately. The
call validates (`Buffer::try_edit` rules), un-previews every tab showing the document,
maps other views' selections, updates syntax and publishes `Changed`. Typing / editor
commands use `wb.edit_active(|buf, sels, cfg| ...)` (or `wb.notify_edit(doc, Some(view),
&edits, EditOrigin::User)` after undo / redo), which reports through the same path.
LSP edits always pass the version their request was made at (rename, format, code action,
late `additionalTextEdits`); `documentChanges` wins over `changes`.
**Workspace edits** (`lsp::edits::apply_workspace_edit[_at]`) are all-or-nothing for their
text edits: rename / code-action requests record a `Snapshot` of every open document's
version; when the reply arrives every document it names is opened (unopened files load in
a background tab), then ALL are validated (snapshot / `documentChanges` version / the
server's synced version for `workspace/applyEdit`, edit validity, read-only, containment),
then all are applied in one synchronous pass. Any failure applies nothing ("Could not apply
X: b.rs changed while the language server computed it. Nothing was changed."), rolls back
what was applied and closes documents opened only for the edit. Resource operations (and the
text edits after them) run in order on a worker through `ferrum_workspace::fsops`; a failure
there stops the job and the message lists what was and was not applied.
**Containment**: `lsp::edits::contained(path, roots)` is the one check for text edits and
resource operations alike — the fully resolved real path (symlinks included) must lie inside
the workspace (no folder: the server's root) and in a trusted location; `fsops::apply`
checks again at the moment of the operation and never writes through an existing entry
(CreateFile `overwrite` trashes the old entry, link or file, then `create_new`). Confirmations
(each lists the paths, Cancel default, Apply irreversible): text edits outside the workspace;
anything under `.git/**` or `.vscode/**` (names compared case-insensitively), the real git
directory a `.git` file names (`gitdir:`) and a `core.hooksPath` directory inside the workspace; text edits of files with more than one hard link;
multi-file deletes / overwrites. Deleting (or renaming away) the workspace's `.git` or a folder
containing it, or a Rename / Create with `overwrite` onto it, is refused outright; deletes go to the trash. **Rollback** of a failed edit
restores a snapshot of every participating document (`Workbench::snapshot_doc` /
`restore_doc` over `ferrum_text::Buffer::begin_atomic` / `restore`): text, dirty state, undo
tree, attribution, view selections / scroll / preview flags — never a second edit. The ops
of a snapshotted document stay *pending* in its op log only for the synchronous apply phase
(validate → snapshot all → apply all → `commit_doc` or `restore_doc`); a job commits its
head before it waits for anything (loads, the resource-operation worker, at most 30 s per
operation, a timer drives the deadlines), so the user's typing meanwhile is journaled and
budgeted as usual. A later failure still rolls the head back: `restore_doc` of a committed
snapshot appends compensating `Rollback` ops (and a `HistoryChanged` refusal is reported, the
edit then named as applied). A snapshot dropped without either, or a hold open longer than
`edit::HOLD_CAP` (2 s), is committed at the next `flush_doc_events` (dump-state
`/history/openHolds` is 0 between events). The op log releases holds individually.
**Selective revert across documents** (`revert_group_everywhere`): every document is checked
first (`Buffer::check_revert_group`) and a conflict changes and publishes nothing; then all
are reverted in one pass under ONE `EditContext` (the user, a fresh group: the revert is
itself one group across files, one undo step per file); a document whose text ends up
identical gets `Workbench::notify_version` (a `Changed` without edits: the LSP records the
version and sends no didChange) instead of a delete + re-insert.

### Save pipeline and file lifecycle
**One operation at a time per document** (`docs/lane.rs`): every operation that reads or writes a document's file or changes which
file it is bound to — load, re-read after an external change, Revert File (and the Reload
button), every kind of save, a rename / move through Ferrum — is a request on that
document's lane: `wb.docs.request(doc, lane::Req::..)` then `wb.pump_lanes(cx)`. A request
carries only the intent; it is PREPARED when it reaches the head of the lane, from the
document as it is then. Never start file IO for a document any other way; a new operation
kind is a new `Req` (with its row in the coalescing table and in `tests/lane_model.rs`).
Renames: `wb.request_move(cx, from, to, MoveExec::{Tree, Lsp, Script})` — the rename of the
file on disk waits for the lanes of the open documents it moves, then `host_files_moved`
rebinds them. An idle document has no lane, no timer, no wakeup.

Every save is `wb.save_doc(cx, doc, SaveKind::{Manual, SaveAs, SaveAll, AutoSave, ClosePrompt})`
(`save_active`, `save_all_dirty`, `autosave`, the close / close-all / folder-switch / quit
prompts all call it; a retry or an Overwrite is `wb.request_save(cx, doc, SaveReq { .. })`).
At the head of the lane (`prepare_save`): skip rules (autosave never writes lossy, read-only,
conflicted or deleted documents and never shows a dialog; Save All skips conflicted ones) →
`will_save` participants: `lsp::format_on_save` (bounded 750 ms wait; the LSP calls
`wb.resume_save(cx, doc)`), then trim trailing whitespace / final newline via
`apply_edits(.., EditOrigin::SaveHook, ..)` → conflict check (manual saves of a document
changed on disk ask Overwrite / Compare / Cancel; the external change itself is only a
notification — `disk.changed.<doc>`, Compare / Reload — never a dialog) →
`docs.start_write` on a worker, which checks the file's identity before it writes and
before the rename into place (`ferrum_text::save::Guard`; a mismatch is
`SaveFailure::Changed { written, found }`: the file is not touched and nothing is left
next to it — the text is the document's own, in its recovery data), passes its commit gate
(a cancel before it stops the save; after it the save completes) → `StoreEvent::Saved
{ recorded }` (the save's own journal proof; the document's believed stamp is the one of
the handle the save wrote through). Everything goes through the effects seam
(`ferrum_platform::vfs`, `docs::effects`), which `tests/lane_model.rs` replaces by an
in-memory file system and a job queue to run the real workbench, store and journal.
Save As to an existing path confirms the overwrite (Cancel is the default; when the
document open there has unsaved changes the dialog says so) and closes the document open
there. A save of a document deleted on disk recreates the file and clears `(deleted)`.
Autosave never writes a read-only / lossy / conflicted / deleted document; a dirty one it
skipped shows the status item "Not auto-saved" (no toast) until it is saved.
Remote documents take the same pipeline; their write is the two-phase save
(`RemoteDocs::save_gated`: the server prepares + fsyncs the temp file, the journal's saved
record is made durable, then the server renames) and their failures add
`SaveFailure::NotConnected` (toast "Not connected to WSL: Ubuntu: ..." with Reconnect) and
`SaveFailure::RemoteIncomplete` (a timed-out / lost save: toast, document stays dirty).
Save As of a remote / untitled document in a WSL window goes into the distro
(`save_as_to_remote`); a cross-host Save As is refused with a message.
Close flows: `close_view`, `close_all_then(cx, AfterCloseAll::{Nothing, OpenFolder(..)})`,
`request_quit` — Save All saves dirty documents one by one (each may prompt), any Cancel
stops the flow (and clears a pending quit). Closing an editor whose document has a save
running or queued waits for that save; quit never exits under a write on its way and after
4 s asks "Still saving N file(s)." (Wait / Quit Anyway — unsaved work stays in the recovery
data); a long-running lane operation shows in the status bar after 0.8 s (click, or
`workbench.action.files.cancelPendingOperations`, cancels it). `open_folder` (Open Folder,
Open Recent, folder drop, opening a directory) goes through `close_all_then`. File moves
from the explorer and LSP resource ops go through `wb.request_move` (above) and complete in
`wb.host_files_moved(from, to)`; deletes and watcher removals call `wb.files_deleted(path)`
/ `host_files_deleted`: documents are rebound (path, lookup, watcher, language) and get
`Renamed`; deleted ones stay open marked `(deleted)` and get `Deleted`. Modals are a queue:
`wb.show_modal(Modal::new(..))` never replaces the one on screen; `.for_doc(doc)` ties a
dialog to a document, and a queued (or shown) dialog whose document closed is dropped (its
callback runs with the cancel choice).

### Crash recovery (`journal/`)
Unsaved changes of every file and untitled document survive a crash or kill (VS Code's "hot
exit" restore).
On by default (`ferrum.journal.enabled`, default `true`; user layer, or a trusted
workspace): for local files, Untitled documents and WSL documents. The first recovery shows
one note (`journal::ui::first_recovery_message`, key `recovery.firstNote` in the state's
`dont_show`, so once per state folder) with Learn More (`ferrum.journal.learnMore`); no
prompt is added to ordinary use.
Not yet verified on Windows (harnesses run on Linux only).

- **Edit path**: `notify_edit` calls `wb.journal.note_edit(doc)` (a `Vec` check). The first
  unjournaled edit arms ONE timer (`TIMER_JOURNAL`, `ferrum.journal.flushIntervalMs`, default
  1000, clamped 100..60000); when it fires — or on focus loss, before a save, at quit — every
  marked document's committed ops are pulled (`Buffer::take_committed`, borrowed), encoded into
  one batch and sent with an O(1) rope clone to the single writer thread (`ferrum-journal`),
  which frames, checksums, writes and fsyncs (one fsync per journal per burst). No disk IO,
  fsync or document-sized hashing on the UI thread. Nothing dirty: no timer, no wakeup; the
  writer blocks on its channel.
- **Lifecycle**: a document's journal starts at its first unsaved edit (header + a snapshot of
  the base text for files up to 16 MiB, so the journal is self-contained: a changed / deleted /
  unreachable file can still be offered as a copy; larger files get a snapshot when their base
  is at risk — `Journal::base_at_risk` on an external change or delete while dirty — and before
  an in-place save). A save drains the ops, the save worker writes + fsyncs the `saved` record
  (preceded by a snapshot for an in-place write) from the `SaveSnapshot::write_with_hook` hook
  (after the temp file is synced, BEFORE the rename), then renames; once the document is clean
  the journal gets `close` and is removed (`disk_synced`: `Reason::Saved`, only when the bytes
  written are the ones of the saved record the writer acknowledged — `SavedProof::of_save`;
  `reloaded(ReloadWhy)`; Discard: the user's press). "Clean" is a fact: `Document::disk_text`
  is the identity of the text a completed load / save / reload confirmed, `DocStore::mark_clean`
  refuses otherwise, and Revert File (`DocStore::revert`) is clean only when its reload lands
  (else `StoreEvent::RevertFailed`, told). Closing a document (clean as a fact —
  `Nothing::clean_document` — or "Don't Save" PRESSED for it at its current version: a dirty
  one closed without that press keeps its journal) and a quit after the user decided write
  `close` and remove; presses expire right after the action they authorise. Rotation: past `ferrum.journal.maxSizeMB` (default 64;
  and past 2× the document size) or 200k ops, on a rebind (`Journal::rebound`: Save As,
  explorer / LSP rename — into the new path's directory, the old one gets a PATH record first),
  on Delete Recovery Data and on Retry: a new segment from a snapshot, chained to the old one,
  made durable BEFORE the old one is closed as superseded and removed; a failed start keeps the
  old one live but shows Recovery off (retried once the journal doubled; capped at 4 × the
  rotation size). Total budget 16 × maxSizeMB, live growth included: beyond it nothing more is
  appended and no
  new journal starts (told). A crash or kill (`faults::crash`) leaves the journals.
- **Removal**: `journal::store::remove(targets, &Reason)` is the only code that unlinks
  recovery data (`Reason::User / Saved / Covered / Nothing / OwnRun`, each built only from its
  evidence); directories Ferrum creates get 0700 explicitly and their parent is fsynced.
- **Failures are told** (`writer::Event` back to the UI with a wake): start / lock / write /
  fsync failures, the size cap and a writer panic give ONE warning per cause per session
  ("Crash recovery is not available for '<file>': <reason>.", **Retry**) and the status item
  **Recovery off** while some dirty document is unprotected; a failed lock means not journaled
  at all. Protection = `Journal::protected` (the writer confirmed the current segment, no
  failure since; Retry stays "off" until confirmed); dump-state lists only those segments and
  `journal.invariant` (protected ⇒ a present, locked, never-shrinking segment).
- **Asynchronous results** (the operation lane, see "Save pipeline" above): one
  operation per document at a time, so a result always belongs to the head of its lane
  (its token; an answer for a cancelled operation is dropped). A revert the user typed over
  is `StoreEvent::RevertStale` ("'X' was edited while it was being reverted; your changes are
  kept.", **Revert Again**); a Revert reaching the head after a save made the document clean
  is `RevertSkipped`. Each save carries its own journal proof (`SaveHook::proof` →
  `StoreEvent::Saved { recorded }` → `Journal::disk_synced(docs, id, recorded)`); recovery
  data goes only on the proof of the save that landed. `Journal::quit` writes a decision
  record (`journal::decisions`, `decided-*.fjd`) before the journals of "Don't Save" are
  removed; the next scan applies a record that is still there. An emptied Untitled keeps
  its journal while `buffer.can_undo()` and is restored quietly. Script steps (tests):
  `explorer-move <from> <to>` (a rename through the move book, as the explorer does),
  `fs-rename <from> <to>` (another program renames), `bench-save <n>` (Ctrl+S to clean).
- **Copies**: every copy derived from one original holds it, reference-counted
  (`Journal::originals`: copy notifications and opened copies); an opened copy's journal
  carries `copy_of` / `copy_kind`, so a copy open at a crash (or opened before a WSL host
  connected) is recognised and the same work is offered once.
- **Save-protocol crash points** (`workbench.test.crashAt {"point"}`): `save.beforeSavedRecord`
  → disk unchanged, header base matches: everything restored; `save.afterSavedRecord` → disk
  unchanged (rename never happened), the saved record does not match the disk, the header does:
  everything restored; `save.afterRename` → disk = the saved text, the saved record matches,
  nothing after it: nothing to restore, the journal is removed. Also `journal.midBatch`,
  `journal.beforeFsync`, `journal.startBeforeFsync`, `journal.rotateBeforeRemove`; faults
  `journal.startError`, `journal.writeError`.
- **Recovery** (never on the UI thread): opening a file stats `<journals>/<key>`; the loader
  classifies the file (present / missing / unreachable: `journal::Reach`), recovers every chain
  of leftovers against the bytes just read (`journal::restore`; the one matching the disk is
  rebuilt in place, replaying every op with its recorded author and group; the others become
  copy offers), and locks what it recovered. At startup a scan thread (a single directory
  read when there is nothing) reopens at most 20 documents of the last session (the process
  that wrote the newest journal) and lists the rest ("N files have unsaved changes from a
  previous session." → **Review…** quick pick; **File: Check for Recoverable Files** rescans).
  The recovered document gets a new journal chained to the old one (adoption); the old files
  are removed once its first batch is durable. A restored document is *undecided* until Keep,
  the user's own typing (exact restores only) or an explicit save: auto-save of every mode
  skips it (status hint), Save All asks ("Also save N documents restored from a previous
  session?"), the quit / close prompts label it. What the user sees (non-modal toasts, `ui.rs`):

| Outcome | Notification | Buttons |
|---|---|---|
| exact base match | "Restored unsaved changes to '<file>' from a previous session." (info; document dirty) | **Keep**, Discard (back to the disk text), Compare with Saved |
| damaged journal | "Restored unsaved changes to '<file>' from a previous session. The recovery data was damaged: the last N change records could not be restored." (warning) | same |
| file changed on disk since | "Unsaved changes to '<file>' from a previous session were not restored because the file on disk is not the one they were made to (it changed since, or a save of it was interrupted). You can open them as a copy." (the file is opened as it is) | **Open Recovered Copy** (untitled buffer), Discard |
| file deleted / renamed | "'<file>' no longer exists. Its unsaved changes from a previous session can be opened as a copy." | **Open Recovered Copy**, Discard |
| another session too | "Another Ferrum session also had unsaved changes to '<file>'. They were not applied to the file; you can open them as a copy." | **Open Recovered Copy**, Discard |
| moved (Save As / rename) | "Unsaved changes from a previous session belong to '<new>' (it was renamed or saved under that name). You can open them as a copy." | **Open Recovered Copy**, Discard |
| no copy, file missing | "Unsaved changes for '<file>' exist but cannot be applied because the original file is missing; they will be restored if the file reappears." | Discard (kept until then) |
| no copy, file changed | "Unsaved changes for '<file>' exist but cannot be applied because the file changed on disk since and the recovery data holds no copy of the text; they are kept and will be restored if the file returns to that version." | Discard |
| unreachable | "Unsaved changes for '<file>' from a previous session were kept untouched: the file cannot be reached (<why>). They will be offered when it can be reached again (reopen it, or run 'Check for Recoverable Files')." | Check for Recoverable Files |
| other window live | "'<file>': This file has unsaved changes in another Ferrum window. This window shows the version on disk." | none |
| untitled | "Restored unsaved 'Untitled-N' from a previous session." (keeps its number when free) | **Keep**, Discard (closes it) |
| written by a newer Ferrum | "Recovery data for '<file>' was written by a newer version of Ferrum and was left untouched." | Discard |

- **Safety**: journals are hostile input (link-free open, regular files only, streaming,
  2 GiB read cap, CRC + salt + sequence checks, a journal is used only from the directory its
  header names — one planted elsewhere is left untouched); recovery restores text only — it
  runs nothing and applies no setting. `ferrum.journal.*` (`enabled`, `flushIntervalMs`,
  `maxSizeMB`) are in `trust::is_restricted_key`: user layer only in untrusted workspaces (a
  workspace can neither disable nor redirect recovery). **Privacy**: a journal holds
  everything typed, INCLUDING text that was later deleted or undone (a pasted password stays
  in the journal until the document is saved or closed and the journal deleted; deleting
  does not erase disk blocks). Command **Developer: Delete Recovery Data**
  (`ferrum.journal.deleteRecoveryData`, confirmed) removes every journal no live session
  holds — always through the lock check, journaling on or off — reports how many were kept
  because other windows use them, and rotates this window's own (history dropped, protection
  kept).
- **Remote documents** (WSL): the journal stays client-side, directory
  `hash128("wsl+<distro>:<canonical remote path>")` (`journal::dir_key_for_remote`), header
  `path` = that key; base identity = the server's raw length + `hash128`; the saved record is
  written in the two-phase save's gate (before the server renames). The startup scan keeps
  remote leftovers in `wb.pending_remote_recovery` until that host is connected, then opens
  the documents (recovered by the loader against the server's bytes); they are not in the
  "Review…" list (nothing about them can be checked without the host). Quit while
  disconnected with dirty remote documents: "Quit and Keep Changes" (`quit_keep_journals`).
  Crash point `save.beforeCommit` (saved record durable, server has not renamed).
- **Scripted tests**: the normal end of a script is a decided quit (journals are closed and
  deleted, so runs stay independent); step `crash` (hard exit, code 99, no cleanup) leaves them; test-only commands
  `workbench.test.journalFlush` (flush and wait until durable), `workbench.test.crashAt`,
  `workbench.test.leftover`; dump-state `/journal` (`enabled, dir, intervalMs, timerArmed,
  pending, segments, protectionOff, undecided, leftovers, scanDone, fsyncs, batches, durable,
  bytes, writerWakes, errors, started, deleted, rotations, rotationFailures, peakBatch,
  uiNanos, uiEdits, restored, pendingActions, scans`). Tests: `tests/journal_app.rs`,
  `tests/journal_sessions_e2e.rs` (end to end), `tests/journal_recover_chains.rs` (chains),
  `tests/journal_service.rs` (in-process: randomized kills, 80 MB paste, budgets),
  `tests/journal_kill.rs` (`--ignored` SIGKILL matrix), `ferrum-text` `tests/journal.rs` /
  `journal_alloc.rs` (format).

### File dialogs (`dialogs/`)
Open Folder (ctrl+k ctrl+o, the welcome page, the Explorer's empty-state **Open Folder** button),
Open File (ctrl+o, several files allowed), Save As (ctrl+shift+s, and the first save of an
untitled document, also inside the quit / close Save All flows) all go through
`dialogs::{open_folder, open_file, save_as}`:
1. `files.simpleDialog.enable` (default false) -> the built-in dialog (below). Otherwise a
   `DialogRequest` goes to `wb.dialogs.service` (`ferrum_platform::dialog::DialogService`): the
   system dialog runs on its own thread, the UI thread keeps handling input and painting, the
   answer comes back through a channel + the waker (`dialogs::on_wake`). Backends: Windows common
   item dialog (owned by the window, STA thread); Linux XDG portal, then zenity, then kdialog
   (helpers resolved outside the workspace, fixed argv); under WSL (setting
   `ferrum.dialogs.wslWindowsPicker`, default true, user layer only) the Windows picker through
   `powershell.exe`, used only when no Linux helper exists. `Unavailable` -> the built-in dialog.
2. One system dialog at a time: a second request is ignored (`/dialog/ignored`; Windows brings the
   open one to the front). While it is open, our own dialogs queue behind it (`show_modal` does not
   bring one to the front) and the status item `status.fileDialog` ("Waiting for the file dialog",
   click = `workbench.action.files.cancelDialog`) shows. Quit (and window close) closes the dialog
   first (`dialogs::cancel_open`, never waits); a cancelled Save As stops the save flow.
3. Start folder (`dialogs::start_dir`): the active (or saved) file's folder, else the workspace root,
   else `state.json`'s `last_dialog_dir` (the folder the last dialog ended in), else home.
4. Answers are validated like any opened path (`validate_folder` / `validate_open_file` /
   `validate_save_target`: absolute, no control characters, no FIFOs / devices / folders where a file
   is expected, Windows device names / streams / reserved names refused) and then take the usual
   path: Open Folder -> `request_open_folder` (unsaved-changes prompt, then the trust prompt), Open
   File -> `open_file`, Save As -> `save_as_to_confirmed` (the save pipeline). Answers arrive in a
   wake, so a dialog they raise is a *background* dialog (input-guard rule 3).
5. Save As confirmation (`dialogs::save_as_confirmation`): the system save dialog already asked
   "replace?" (Windows, portal, zenity 3 with `--confirm-overwrite` / zenity 4, kdialog, the WSL
   picker; `BackendAnswer::overwrite_confirmed`), so a plain overwrite — and replacing a file open in
   a CLEAN editor — is not asked again; a target open with UNSAVED changes is always asked (only we
   know), and so is an overwrite when the dialog did not confirm (the built-in dialog, unknown zenity).

**Built-in dialog** (`dialogs/simple.rs`, `QuickMode::Path`): the path prompt with a live listing of
the typed folder (worker thread, at most 5000 entries, FIFOs / devices never opened and not listed),
folders first with a trailing separator, hidden entries only when the typed segment starts with a dot,
`~` and `..` (also a `../` row), Tab or Right at the end completes the highlighted entry; Open Folder
has a **Select Folder** first row (Enter picks the typed folder; Enter on a listed folder picks it),
Open File enters folders and opens files, Save As saves the typed name unless the selection was moved
onto a listed file. Windows: `C:` completes to `C:\`, an empty text lists the drives, `\\server\share\`
roots. The path rules are `ferrum_platform::dialog::simple` (both styles unit-tested on Linux).

**Scripted mode never opens a real dialog**: `Workbench` uses `FakeBackend` in headless / `--script`
runs (also windowed scripts). Steps: `dialog pick <path>...` (a system dialog that confirmed an
overwrite itself), `dialog pick-noconfirm <path>...`, `dialog cancel`, `dialog unavailable [reason]`;
dump-state `/dialog` (`open`, `purpose`, `request/{kind,title,startDir}`, `started`, `ignored`,
`fallbacks`, `last`) and `/timers`. Tests: `tests/dialogs.rs`, `dialogs` unit tests,
`ferrum-platform` `dialog::*` and `program` unit tests.

### Dialogs (`modal.rs`): safe by construction
`Modal::new(message, detail, buttons, cancel, cb)` makes the `cancel` button the default and
every other button *dangerous*; declare non-destructive buttons with `.safe(i)` or
`.safe_default(i)` (safe and focused first, e.g. "Save" of Save / Don't Save / Cancel), and
mark `.irreversible(i)` what cannot be taken back (Trust Folder, Delete Permanently, Discard
Changes, Don't Save, Reload over unsaved changes, Overwrite / Replace, server edits outside
the workspace or in `.git` / `.vscode`). `.for_doc(doc)` / `.for_folder(root)` drop the dialog
when its document closes / another folder opens. Input rules (widget properties):
1. **Input guard**: every key and mouse event is ignored for `modal::INPUT_GUARD` (400 ms)
   after the dialog became the front dialog (shown or advanced from the queue, or the window
   regained focus), measured on `Workbench::clock` (real time in a window; a virtual clock in
   scripted mode, moved only by the `advance <ms>` step). Key repeats never move focus or
   activate. One exception: a dialog raised by the user's own command in the same input event
   (Ctrl+W) takes a plain Enter inside the guard on its SAFE default button (Ctrl+W, Enter
   saves); a swallowed Tab / arrow / click before that Enter cancels the exception.
2. Escape = cancel; Enter activates the focused button, a dangerous / irreversible one only
   after a focus move (Tab / Shift+Tab / arrows) made after the guard. Arrow keys stop at the
   ends (no wrap), Tab / Shift+Tab cycle.
3. A dialog raised by a background event (a wake, a timer — not the user's own key / click /
   command) and every dialog advanced from the queue takes Enter only after the guard, and
   only on a SAFE focused button (Don't Trust, Cancel); a dangerous one
   still needs the focus move. The dialogs that can appear WITHOUT
   the user's own input event: (a) none any more over an editor the user is typing in —
   "'X' has changed on disk." is a notification (`disk.changed.<doc>`, Compare / Reload);
   recovery (restored / copy / leftover) and remote-offline messages were notifications
   already; (b) the delayed CONSEQUENCE of the user's own action, which may take the
   keyboard when it arrives: the questions of a Save (changed on disk since you opened it —
   when the save's worker found the change —, read-only, invalid characters, a Save As
   target that became dirty), a language server's workspace-edit confirmation after the
   user's rename / code action, an agent's start confirmation after the user sent a
   message, the trust question after the user opened a folder (remote: after the
   connection came up); (c) a timer: "Still saving N file(s)." 4 s into a quit that waits —
   the window takes no edits then anyway. The button a bare Enter reaches is always flagged safe
   (`Modal::became_front` repairs a dialog built otherwise; `modal.rs` tests enumerate the builders).
4. Mouse: press AND release on the same button, the press after the guard.
5. Space / printable keys never activate; a dialog consumes every event. File drops and
   window-close requests are refused while a dialog is up (the other events that skip the
   dialog — wake, timer, resize, scale, focus — make no user-visible decision).
6. The FOCUSED button is painted filled (primary) with a 2 px focus ring; every other button,
   the default included once focus left it, is secondary.
A dialog appearing mid-drag (also during a background wake) clears the drag. Paths in dialogs
go through `crate::pathfmt` (control / bidi characters escaped, long paths shortened in the
middle, long lists end in "… and N more"); a token wider than the dialog is broken, never clipped.

### Reading files someone else controls
`ferrum_workspace::safe_read::{read_file, read_to_string, read_optional, check_regular}`
with a `ReadPolicy { max_bytes, symlinks: Refuse | Follow | FollowWithin(roots) }`: regular
files only (FIFO / socket / device refused before anything blocks; opened `O_NONBLOCK`,
re-checked with `fstat`), size cap from the metadata AND while reading. Settings layers (user:
follow; workspace: only within the folder), keybindings, themes (and their includes), UI
state, state, trust decisions, document loads (background loader, `MAX_FILE_BYTES`), Compare,
the SCM diff view and search Replace go through it; `open_file` refuses non-regular files
with a notification; `ignore`-crate walks skip directories whose `.gitignore` / `.ignore` /
`.git/info/exclude` is not a regular file (`safe_read::guard_walk`; a missing one — including
ENOTDIR when `.git` is a *file*, as in worktrees and submodules — is fine). `FollowWithin`
resolves the WHOLE path (a `.vscode` directory symlinked outside the workspace is refused).

### Settings key paths
`"a.b.c": 1`, `{"a": {"b": {"c": 1}}}` and `{"a.b": {"c": 1}}` are the same key path.
`ferrum_workspace::settings::{lookup, restrict_layer, path_restricted, layer_tree,
flatten_layer}` are the one normalisation every consumer uses: `Settings::value` / `get*` look
keys up by path in every spelling, and the trust restriction removes every member whose fully
flattened path (or a dotted prefix of it) is restricted, at any depth (also inside objects in
arrays) — so no consumer can be bypassed by spelling a key differently.

### Workspace trust
`crate::trust` is the one service. **`trust::decide(path) -> Trusted | Untrusted |
Undecided`** answers "may code from this location run / its settings apply?" for any file or
folder, and every consumer asks it: the LSP (a document gets a server only if its own
location AND the server root are trusted), the workspace settings layer and Git hooks (for
the open folder, cached in `wb.trust` / `wb.is_trusted()`; no folder = no workspace layer),
the containment check of server edits, and the language-server program check
(`lsp::check_command`, run by the manager before every spawn: the command is resolved to an
absolute path; a relative path or a relative `PATH` entry is refused, so is a program in an
untrusted folder). Rules:
1. An **opened folder** is trusted only by a record for exactly that folder
   (`decide_open_folder`): a trusted parent never trusts a folder opened below it (it
   prompts; the prompt offers "Trust Folder" for that folder only — no "trust the parent").
   `decide` applies this centrally to every path inside the open folder.
2. **Loose files** (no folder open, or outside the open folder) are decided by the nearest
   recorded ancestor; a folder recorded untrusted inside a trusted one is untrusted.
3. `/`, `$HOME`, any folder with fewer than 3 path components, system folders, the user's
   config / cache / data / state folders (and ancestors of any of these), the children of
   `/mnt`, `/media`, `/run/media` and `/home` (whole drives, other users' homes), any mount
   point (device differs from the parent's, or listed in `/proc/self/mountinfo`) and its
   ancestors, and under WSL `/mnt/<drive>/Users[/<name>]` can never be recorded trusted
   (`trust::trust_refusal`; `record_to` refuses, `decide` ignores such records; the command
   explains and suggests trusting the project folder). The XDG Downloads / Desktop / Documents
   folders themselves can be trusted but the prompt adds a warning line.
4. A server root that CONTAINS a folder recorded untrusted is refused (status item names it).
5. Records carry the folder identity: device + inode + birth time (statx `btime`, where the
   filesystem reports it); any mismatch is undecided; undecided counts as untrusted.
6. `Workspaces: Manage Trusted Folders` (`workbench.trust.manageFolders`) lists every record
   and removes one.
**Remote folders** (WSL, SSH, containers) follow the same rules, keyed by host AND path:
`wsl+<distro>:<path>`, `ssh-remote+<host>:<path>`, `attached-container+<hex of the name>:<path>`,
with the identity the SERVER reports; a decision for one host never applies to another (a
`/srv/app` trusted on `ssh-remote+box` is undecided on `ssh-remote+other` and in a container).
Nested git repositories / submodules below a trusted open folder are part of it (no separate
prompt) unless recorded untrusted — and then rule 4 stops servers rooted above them.
**What the identity does and does not defend against**: `rm -rf proj && git clone evil proj`
usually reuses the inode number, but the new directory has a new birth time, so the decision
is undecided again. A trusted record WITHOUT a birth time (older file) is undecided whenever
the filesystem now reports one for the folder (the user is asked once; the new record stores
it). It does not help on filesystems that report no birth time at all (9p `/mnt/c`: a reused
inode on the same device matches; the prompt says identity checking is weaker there), nor against changes INSIDE a trusted folder (a `git pull` of
hostile code into a folder you trusted is still trusted — trust is about who controls the
folder, not its current content).
Decisions persist in `<config>/workspace-trust.json` (`{"trusted": [{"path", "dev", "ino",
"btime"}], "untrusted": [...]}`; write them with `trust::record` / `record_to`; path-only entries
are read as untrusted / undecided; entries without `btime` match on device + inode only where the folder has no birth time either). Only an
undecided open folder shows the prompt ("Don't Trust" is the default, trusting is irreversible:
a deliberate focus move + Enter after the input guard, or a click). The prompt carries its
folder and identity: it is dropped when another folder opens and its answer applies only to
that same folder. A file outside every trusted folder (loose file, another folder's file) gets
no server, the status item "Restricted: no language server for this file" and
`workbench.trust.trustFileFolder` (Cancel default). Servers and agents stop on every folder
switch and when trust is revoked; a trust change re-reads both settings layers. The trust
prompt also says that coding agents follow the folder's own agent configuration.
**Language-server table**: `lsp::config::server_tables` builds the server table (command, args,
env, initializationOptions) per server root by the same rule: user layer for every server, user +
workspace layer of a TRUSTED open folder only for servers rooted inside it
(`LspManager::set_configs_scoped`). **Language-server configuration** (`lsp::config::ConfigTable`): `workspace/configuration` is
answered ONLY from the user layer plus the workspace layer of a TRUSTED open folder that
contains the server's root (`LspManager::set_settings_scoped`); an untrusted / undecided
folder's layer is never sent, not even its unrestricted keys. **Residual risk**: a trusted
folder's settings may still name paths outside every trusted root (`linkedProjects`,
`sysroot`, `tsdk`, `*.path`) that make a server load code from there; we cannot know every
server's schema, so every workspace key sent is logged (Output: language server log) and
listed in the language-server status tooltip, with the keys whose value is an absolute path
outside the folder listed separately.
While the folder is untrusted: no language server is spawned (status item
"Restricted Mode: language servers disabled"), Git hooks / repo filters are off, and the
settings accessor ignores workspace values for `trust::is_restricted_key` keys
(`ferrum.lsp.*`, `ferrum.languageServer.*`, `terminal.integrated.*`, `git.*`, `files.enableTrash`,
`explorer.confirmDelete`, `editor.formatOnSave`, and any key whose last segment names a
path / command / program / shell / args / env / cwd / server) — this is enforced in
`ferrum_workspace::Settings::set_workspace_restriction`, so every `wb.settings.get*` is
trust-aware; build settings with `trust::load_settings(root, trusted)`. Reading a new
program-selecting setting needs no extra work if its name matches the heuristic; otherwise
add it to `is_restricted_key`. The terminal only starts a shell after a deliberate user
action (toggle / new / focus, Enter or click on the placeholder), never because a restored
layout shows the panel; it starts in the folder root with the trust-aware settings (it has
no other cwd-derived behaviour).
Explorer listings are chunked: a directory shows at most `tree::DIR_CHUNK` entries plus an
"N more…" row that lists the next chunk (`FileTree::load_more`); copying a folder skips FIFOs /
sockets / devices and reports them (`OpOutcome::skipped`).
Explorer file decorations (git colors / badges): `wb.file_decorations.push(Box::new(provider))`
implementing `FileDecorationProvider`.

### Source Control (`scm/`)
`scm::install` wires the Source Control view (`scm/view.rs`), the gutter, explorer decorations,
the branch item and the git commands; the repository state comes from the host's git service
(`host::services::HostGit`: `ferrum_workspace::git::GitService` locally, the server's inside
WSL). User operations (stage / commit / checkout / ...) go through `scm::run_op`.

**Worktrees section** (`scm/worktrees.rs` state, queue and dump; `scm/worktrees_view.rs` rows and
painting). A collapsible section under the
changes lists `git worktree list` with size, creator, safety badge and last activity. All git,
directory walks and `/proc` reads run on a worker (`ferrum_workspace::git::worktrees::ops::handle`
locally, `GitWorktrees` / `GitWorktreesDone` to `ferrum-server` in remote windows); the UI thread
only drains results. At most one request runs per window: scans coalesce, actions queue FIFO and
are never dropped (they are discarded with a warning only when the window goes to Agent Mode).
Commands (category "Git"): `git.worktrees.show` (Show Worktrees, expands and scans),
`git.worktrees.refresh`, `git.worktrees.cleanSafe` (Clean Up Safe Worktrees),
`git.worktrees.deleteCache` (Delete Build Cache), `git.worktrees.delete` (Delete Worktree…),
`git.worktrees.prune` (Prune Stale Entries), `git.worktrees.unlock` (Unlock Stale Lock); the row
commands take a path argument. Every action re-classifies the row on the worker and refuses a
row that changed since the user saw it. The section paints with the usual primitives (no GPU,
no Ember / Rust fill in the side bar; `the_section_paints_rows_and_marks` checks the dump-painted fills).
Status bar: `scm.worktrees.reminder` (`Agent worktrees 34 GB`) when the agent worktrees pass
`git.agentWorktrees.sizeReminder` (GB, default 5, 0 = off; passing it also sends one notification per crossing with a Free Up Space button that runs `git.worktrees.show`); click runs `git.worktrees.show`.
While a row is safe to delete, the expanded section has a button under its header (`Free up 4.2 GB`,
the amount of the `git.worktrees.cleanSafe` confirmation it opens). The chat's `···` menu has
"Free Up Space from Agent Copies..." (`git.worktrees.show`) while a repository is open.
Tests: `tests/scm_worktrees.rs`; the ignored `measure_twenty_worktrees` and
`worktrees_screenshots` are run by hand.
`dump-state` `/scm/worktrees`: `rows` (path, badge, creator, sizes, caches, note), `busy`,
`queuedActions`, `queuedScan`, `scans`, `lastRequest`, `agentTotal`, `error`, `unsupported`,
`expanded`, `message`, `textsBuilt`, `reminder` (`total`, `turnEndPending`), `lastSized`.

**Git sync** (`scm/sync.rs`, VS Code's `extensions/git` `SyncStatusBar`, `commands.ts`,
`actionButton.ts`, `autofetch.ts`):

| VS Code | Ferrum |
|---|---|
| Sync item right of the branch: `$(sync)` + `{behind}↓ {ahead}↑` when either is non-zero, tooltip `syncTooltip` ("Pull 2 and push 1 commits between origin/main", "Synchronize Changes"), runs `git.sync` | `status.scm.sync` (priority 99, right of `status.scm.branch`); the branch item has no counts any more |
| While a sync / pull / push runs: `$(sync~spin)`, no command, "Synchronizing Changes..." | the same (fetch too, except autofetch); the spinner is a 125 ms timer armed only while an operation runs; the SCM view shows a progress bar under its title |
| No upstream: `$(cloud-upload)` "Publish Branch" → `git.publish` | only when the repository has a remote (Ferrum cannot publish to GitHub); detached HEAD, unborn branch, no remote, Restricted Mode, an unreachable host, a WSL server without `git-sync`: no item |
| `git.sync` confirmation "This action will pull and push commits from and to 'origin/main'." OK / OK, Don't Show Again / Cancel (`git.confirmSync`) | the same modal: Cancel is the default, OK needs the deliberate focus move; "Don't Show Again" writes `"git.confirmSync": false` to the USER settings |
| Sync = pull (`git pull [--rebase] --tags <remote> <branch>`, `git.rebaseWhenSync`, the user's `pull.rebase` honoured) then push (`git push <remote> <branch>:<upstream>`) when the branch was ahead | the same; a failed pull stops (nothing is pushed) |
| Errors: `handleError` messages ("There are merge conflicts...", "Please clean your repository working tree before checkout.", "Can't push refs to remote. Try running "Pull" first to integrate your changes.", "Git: <first line>") with "Open Git Log" | the same, sticky; the log is the Output panel's "Git" channel (`scm/gitlog.rs`; the channel picker at the panel's top right); conflicts also "Show Changes"; success and Cancel are silent |
| `git.pull`, `git.pullRebase`, `git.push` (no upstream: "The branch 'x' has no remote branch. Would you like to publish this branch?"), `git.fetch`, `git.publish` (several remotes: a pick), `git.showOutput` | the same ids and titles ("Git: Pull", ...); the view's "..." menu: Pull, Push, Checkout to..., Fetch, Commit, Pull, Push ›, Create Branch..., Show Git Output; "Pull, Push ›" opens Sync / Pull / Pull (Rebase) / Push / Fetch |
| Action button "Sync Changes 1↓ 2↑" / "Publish Branch" in place of Commit when nothing is to be committed (`git.showActionButton`) | the same |
| `git.autofetch` (default false), `git.autofetchPeriod` (180 s) | one one-shot timer (`TIMER_AUTOFETCH`), armed only while the setting is on, the folder trusted and a repository: zero wakes while off; autofetch is silent |
| askpass | none yet: `GIT_TERMINAL_PROMPT=0`, the askpass programs fail, ssh gets `-o BatchMode=yes` unless the user set an SSH command; credential helpers keep working. An authentication failure: "Git: Authentication failed for '<url>'. Configure a credential helper or SSH key, or run the command in the terminal." with **Open in Terminal** (a new terminal — the distribution's in a WSL window — with `git push` etc. typed, not run) |

Operations run in `ferrum_workspace::git::net` (module docs: trusted only, hooks run as for
every trusted user operation, no timeout, Cancel kills the process group / Job Object, URL
credentials stripped from every message and log line), one at a time; a progress
notification with **Cancel** appears after 2 s. In a WSL window the server runs them
(`GitNetReq`, protocol 7). Dump-state `/scm/sync` (`running`, `started`,
`autofetches`, `autofetchArmedMs`, `last`: op, ok, error kind, message, url). Tests:
`tests/git_sync.rs` (local bare repositories as origin, a loopback 401 server for
authentication, a fake ssh for cancellation; the same flows through the local server
harness), `ferrum_workspace::git::net` unit tests.

### Energy: what a wake may repaint
`Workbench::on_wake` starts with "nothing changed". Views / panels / extensions return `true` from
`on_wake` only for a VISIBLE change (an LSP log line with the Output panel hidden, a progress update that leaves
the status text alone, an identical git state, a parse of a hidden document and a pty chunk of a hidden
terminal return false); a signature of the chrome (toasts, dialogs, overlays, status text, tabs) catches the rest.
Dump-state `/wakes` and `/redraws` count wakes handled and frames requested (`tests/energy.rs`).
Edits applied during a wake get the same after-event bookkeeping as an input event (`after_wake`).

### Timers (and external links)
Terminal links open with `xdg-open` only for `http` / `https`.

Use `wb.timers.request(cx, delay, id)` with ids >= `workbench::TIMER_USER_BASE` (the scripted
runner fires these; raw `cx.request_timer` timers never fire headlessly). Unknown ids run a
full wake (`on_wake` of every view and extension), so poll your state there.

### Hosts: local or WSL (`host/`)
A window has ONE host: `wb.host` is `Host::Local` or `Host::Remote` (a WSL distribution
through `ferrum-server`). Workspace services are host
enums with the local services' shape: `ws.tree: HostTree`, `ws.finder: HostFinder`,
`ws.git: HostGit` (state `HostRepoState`), `HostSearchHandle`, terminals `HostTerminal`. Paths
in views are `host::HostPath` (`Local(PathBuf)` | `Remote(RemotePath)`): reach the local disk
only through `HostPath::as_local()`; `Workspace::local_root()` is the root for code that is
local-only. Open a file with `wb.open_host_file(cx, &path, opts)` (a remote path opens a
remote document). Documents, LSP, journals and sessions are host-aware: the LSP glue
talks to `lsp::backend::{Mgr, Client, ServerKey}` (`Local(LspManager)` | `Remote(RemoteLsp)`,
requests through `ferrum_lsp::Requests`), and URIs cross the app boundary only through
`lsp::backend::{uri_of, host_path_of}` (a remote document's URI is its REMOTE file URI). Show `wb.host.offline()` instead of data while the
host is unreachable and drop results when `wb.host.generation()` changes. Remote terminal
queries are asynchronous (`host::term::Answer::Later(id)`, answered by a `Reply` event).
Commands: `workbench.action.remote.showMenu`, `remote-wsl.connect`,
`remote-wsl.connectUsingDistro {"distro"}`, `remote-wsl.reopenInWSL`,
`remote-wsl.reopenInWindows`, `workbench.action.remote.close`, `remote-wsl.showLog`,
`ferrum.remote.reconnect`, `workbench.action.terminal.newLocal`; test-only
`workbench.test.remote.kill`, `workbench.test.remote.stop` / `.cont` (SIGSTOP / SIGCONT the
direct test server), `workbench.test.remote.timeout {"ms"}` (request deadline),
`workbench.test.open {"path", "line"}` (open a host path). Dump-state `/remote/linkBytes`,
`/terminalDefault` (what a new default terminal would run), `/benchType` (last `bench-type`). CLI: `--remote wsl+<distro> [path]`, `--folder-uri
vscode-remote://wsl+<distro>/<path>`; scripted mode also `--remote test+direct:<name> <path>`
(the server binary `FERRUM_TEST_SERVER` / next to the exe, started directly). Dump-state
`/remote` (`state`, `label`, `generation`, `tree`, `settings`, `serverCtxt`, ...) and `/title`.
Tests: `tests/remote.rs`.

## Scripted headless mode
`ferrum --script s.txt [--no-render] [--screenshot out.png] PATHS...` runs the real app
offscreen. Steps: `key ctrl+k ctrl+s`, `type text\n`, `text <ime commit>`, `click x y`,
`dblclick`, `tripleclick`, `rclick`, `mclick`, `altclick`, `shiftclick`, `move x y`,
`drag x1 y1 x2 y2`, `mousedown x y` / `mousemove x y` / `mouseup x y` (button held across other steps), `scroll x y dy`, `cmd <id> [json]`, `wait <ms>`, `settle` (until
background work is idle), `shot out.png`, `assert-text s`, `assert-no-text s`,
`assert-state /json/pointer <json>`, `dump-state out.json`, `resize w h`,
`write-file path text`, `blur`, `focus`, `bench-type N`, `drop <paths>` (file drop),
`dialog pick <path>... | pick-noconfirm <path>... | cancel | unavailable` (answer the fake system file dialog),
`advance <ms>` (move the virtual clock the dialog input guard runs on; dialogs ignore input
for 400 ms of it after they appear). A failing step exits with code 1. **Watchdog**: a step
running longer than `FERRUM_SCRIPT_STEP_TIMEOUT` seconds (default 120) aborts the run with
exit code 124 after printing the step, the last 50 log lines and every thread's name and CPU
ticks to stderr; `FERRUM_SCRIPT_TRACE=1` prints each step's start. The test helpers run the
binary through `tests/common::output` (killed and failed with its output after
`FERRUM_TEST_CHILD_TIMEOUT` seconds, default 300).
`wait-for <ms> <json-pointer> <op> <json>` (op `== != >= <= > < contains`) pumps background work
until the dumped state matches (use it instead of `wait`); `ctrlclick x y` / `ctrlmove x y`.
Integration tests in `tests/script_mode.rs` use this with `--no-render`. Dump keys added for
the lifecycle work: `/trust`, `/modalQueue`, `/pendingQuit`, `/quitRequested`, `/docs`
(every document: title, path, dirty, virtual, deleted), `/docEvents` (bus log),
`/active/{virtual,deleted,conflict,diskBytes,text,scrollX}`, `/scm/{gutter,allFresh,diffDocs,gutterWorkerDocs}`,
`/lsp/{pendingRequests,editJobs,activeTracked,restricted,serverRoots}`,
`/modal/{message,detail,buttons,default,selected,primary,dangerous,irreversible,background,guarded,rects}`, `/statusTooltips`, `/lsp/{workspaceKeys,workspaceKeysOutside}`, `/blink/{armed,on}`,
`/docs/N/oplog/{runs,units,committed,pending,textBytes,heapBytes,authors,groups,attributionRuns,undoNodes,historyBytes,evictedRuns,retainedRuns,retainedBytes}`
(op seqs have gaps: never assume density; `retained*` = evicted text kept for the journal until it is pulled),
`/active/{attribution,authorBytes,undoNode,undoBranches}` (attribution: `{start,end,text,author,group,op}` runs, finer than
one run per op; `authorBytes`: bytes per author), `/lsp/docs/N/{version,synced}`,
`/history/{lastRevert,outputTail,openHolds}`, `/toasts` (key, level, message, sticky, button labels), `/statusRects`,
`/lsp/limits` (the applied default and per-language limits), `/lsp/servers/N/limits`,
`/lsp/supervision/{usageReads,badges,sampler}`, `/panelHeader` (the bottom panel's text tabs and
underline), `/chromeFocus` (`part`, `item`, `items`, `ring`: keyboard focus in the title bar,
activity bar or status bar). `dump-painted out.json` writes what one paint draws (texts with
size and colour, rects with fill, border and radius, shadows with their clips) without
rasterising; `tests/forge_polish.rs` audits sentence case and the one-rust rule with it. Extra steps: `click-toast <button label>` (a real click on a
toast button), `hover-status <status item id>` (mouse onto that item: opens its tooltip), `advance-lsp-clock <secs>`
(with `FERRUM_LSP_SIM_CLOCK=1`: the language-server supervisors run on a simulated clock that moves only
with this step, so hours of idle cost microseconds; it is not a command, so it is not a frame;
`FERRUM_LSP_HARD_CONFIRM=<samples>,<ms>`, scripted mode only, shortens the "3 samples spanning 10 s"
confirmation of an explicit hard memory limit so kill tests do not wait 10 s per kill). Scripted runs open folders with the trust
prompt unless `<config>/workspace-trust.json` records a decision (the test helpers write one
with `ferrum::trust::record_to`, identity included).
Tests: `tests/lifecycle.rs` (save pipeline, folder switch, conflicts, preview tabs, rename /
delete, Save As, quit, SCM discard), `tests/trust.rs` (Restricted Mode, provenance, resource
ops), `tests/lsp.rs` (incl. the random-operations mirror invariant).

### Windowed scripts
`ferrum --script FILE --windowed` (or `FERRUM_SCRIPT_WINDOWED=1`) runs the same kind of script inside a REAL
window (`src/wscript.rs`): steps run on a timer in the real event loop, `shot out.png` writes the buffer the
software presenter presented, `assert-presented` checks it equals a from-scratch render of the same scene,
`resize w h` / `maximize` / `restore` ask the window manager. Exit code as in headless mode. The smoke test
`tests/windowed.rs` is `#[ignore]` (needs a display): `cargo test -p ferrum --test windowed -- --ignored`.

## Language features (LSP)
`src/lsp/` (installed from `register_builtin_views`): sync, diagnostics + Problems panel
(`workbench.panel.markers`), completion / snippets, hover, signature help, navigation +
back/forward history, rename, formatting (incl. `editor.formatOnSave`, 750 ms bound), code
actions. Servers come from `Language::lsp` (and `Language::lsp_alt`: a language's other default
servers, carried as `ServerConfig::alternatives`; the manager starts the first whose program the
command check finds, here or on the remote host), overridable with `ferrum.lsp.servers`
(`{ "rust": { "command", "args", "initializationOptions", "env", "enabled" } }`) and
`ferrum.lsp.enabled` (user layer only while the folder is untrusted — and then no server runs
at all). State for tests is dumped under `/lsp`. `ferrum-fake-lsp`
(`src/bin/`) is a scripted server for `tests/lsp.rs`; a response `{"whole_document": {"trim":
true} | {"reindent": "  "} | {"replace": [[a, b]]}}` answers with one edit replacing the whole
document (formatter behaviour, `tests/oplog_app.rs`).

### Language-server resource supervision
`ferrum-lsp` measures every server's process tree on one shared sampler thread and decides
(`LspManager::poll_supervision`); the app (`lsp/supervision.rs`) drains it in `lsp::wake` right after
`LspManager::poll` and presents the result. It adds no wake of its own: the sampler wakes the UI only for a
decision (a threshold crossed, a recovery, an idle shutdown), and a decision repaints only when something
visible changed. `LspManager::usage*` (the last sample: a lock and a map lookup) is read only when an event
arrives, when the status item is hovered (its tooltip opens) and when a menu / quick pick opens, never on a timer
(dump-state `/lsp/supervision/usageReads` counts the reads).

What the user sees (`<name>` is the server's name, e.g. `rust-analyzer`):

| Event | Status item (`lsp.status`) | Notification |
|---|---|---|
| Memory above the warning level | `<name> ⚠ 3.1 GB` (cleared when it drops below 90% of the warning level) | info, once per crossing: "`<name>` is using 3.1 GB (warning threshold 3.0 GB)." — with an explicit `memoryLimitMB`: "... (limit 4.0 GB). It will be restarted if it exceeds the limit." |
| Memory above an explicit limit (3 consecutive samples spanning ≥ 10 s) | `<name>: restarting (memory)`, then `<name>` | warning: "`<name>` used 4.2 GB (limit 4.0 GB) and was restarted." (the warning toast is replaced) |
| Too many memory kills | `<name>: stopped (memory)` | error, stays until dismissed: "`<name>` used 4.2 GB (limit 4.0 GB) and was stopped after exceeding the limit 4 times in 10 min." Buttons **Restart Server**, **Configure Limit** |
| Sustained CPU, nothing pending | `<name> ⚠ CPU 95%` (until it ends) | none (status hint and a log line only) |
| Idle shutdown | `<name>: not running` where the item shows at all (it follows the active file; none is open) | none; one line in the language-server log. Opening a file starts it again |

One live toast per server and kind (`lsp.mem.warn`, `lsp.mem.restarted`, `lsp.mem.stopped`, keyed by language
and root): a repeated warning updates the one on screen; a restart of the server dismisses the warning and
the stopped error. The tooltip (refreshed on hover) and the click menu show: state, memory of the server group
(the figure the limits compare, with its metric PSS / RSS) and of the build tools separately, CPU time, number of processes, the limits in effect, and the actions. Commands (palette
category "Language Server"): **Language Server: Restart** (`ferrum.lsp.restartServer`; `{language, root}`
arguments pick one; with one server it restarts at once, with several a quick pick asks which; it goes
through `LspManager::restart`, so the memory-stopped state is cleared, and it re-checks the trust rules and the
program-resolution check like the first start), **Language Server: Show Resource Usage**
(`ferrum.lsp.showResourceUsage`: one quick-pick row per server, sampled once when it opens) and the hidden
`ferrum.lsp.configureLimit` (Configure Limit: opens the user's settings.json at the limit key).

Settings (user settings.json; all live: a change is applied to the running servers through
`set_default_limits` / `set_limits`). Defaults are in `lsp::limits::default_settings()` (the shared
`ferrum_workspace::settings::default_settings()` is not changed: it cannot tell "absent" from `null`, which these
keys need).

| Key | Default | Meaning |
|---|---|---|
| `ferrum.languageServer.memoryLimitMB` | absent = none (warn only: a server is never killed for memory) | memory of the server group (PSS where available, build tools such as cargo / rustc excluded) above which the server is stopped and restarted, after 3 consecutive samples spanning at least 10 s; `null`, `false` or `0` disables the limit |
| `ferrum.languageServer.memoryWarningMB` | absent = `max(50% of RAM, 4 GiB)` capped at 75% of RAM, at least 512 MiB (with an explicit limit: 75% of it) | warning level (never above the limit); `null` / `0` disables the warning |
| `ferrum.languageServer.maxMemoryRestarts` | 3 | memory restarts allowed within 10 minutes; the next kill leaves the server stopped until Restart |
| `ferrum.languageServer.idleShutdownMinutes` | 5 | shut the server down after this long without an open document (fractions allowed); `0` / `null` disables |
| `ferrum.languageServer.cpuRunawayWarning` | true | status hint when the tree uses 90% of a core for 2 minutes with no request pending (never kills) |
| `ferrum.lsp.servers.<lang>.limits` | none | the same five keys without the prefix, for one language's server (`{ "memoryLimitMB": 6000, "idleShutdownMinutes": 0 }`); unset members inherit the global values |

SECURITY: both `ferrum.languageServer.*` and `ferrum.lsp.*` are in `trust::is_restricted_key`, so while the open
folder is untrusted only the user layer is read (flat, nested and mixed spellings alike): a workspace can
neither lift or disable a limit and idle shutdown nor set one so low that every server dies on start. A trusted
folder's values apply.

At exit `Workbench::shutdown_services` calls `LspManager::shutdown_blocking` (concurrently with the shells,
within `QUIT_BOUND`), which also waits for stops that were already running detached (a memory kill or
idle shutdown in progress), so no server descendant outlives the editor (`tests/lsp_limits.rs`).

Tests: `tests/lsp_limits.rs` (soft / hard / repeated kills, buttons, live settings, untrusted spellings, idle
shutdown, hover / menus, exit), `lsp::limits` unit tests (every spelling of every key), the energy test in
`tests/energy.rs` (a healthy idle server over a simulated day: zero wakes and redraws). `ferrum-fake-lsp` has
resource actions in its `on` table: `alloc_mib`, `alloc_steps`, `free`, `spin_ms`, `spawn_child_mib` (+ `pid_file`),
each optionally `"once": <marker file>`.

## Known gaps
Word wrap, minimap, folding, drag-and-drop in the explorer, encoding changes and multiple
windows are not implemented. Horizontal layout of split groups only (max 3).
