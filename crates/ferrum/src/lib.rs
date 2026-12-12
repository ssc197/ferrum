//! Ferrum application library: the workbench shell and editor. The `ferrum` binary
//! (`main.rs`) is a thin CLI over this crate. See README.md for the extension seams.

// the agent state dump is one large `json!` literal
#![recursion_limit = "256"]

pub mod agent;
pub mod agent_mode;
pub mod app;
pub mod brand;
pub mod clock;
pub mod extensions_view;
pub mod features;
pub mod collab;
pub mod components;
pub mod applog;
pub mod commands;
pub mod dialogs;
pub mod docs;
pub mod editor;
pub mod explorer;
pub mod filemark;
pub mod host;
pub mod dropdown;
pub mod fuzzy;
pub mod icons;
pub mod journal;
pub mod keymap;
pub mod lsp;
pub mod menu;
pub mod mark;
pub mod modal;
pub mod notify;
pub mod output;
pub mod pathfmt;
pub mod quick_input;
pub mod renderer;
pub mod routines;
pub mod scm;
pub mod search_view;
pub mod script;
pub mod secret_input;
pub mod settings_ui;
pub mod statusbar;
pub mod tabs;
pub mod terminal;
pub mod theme;
pub mod tooltip;
pub mod trust;
pub mod url_handler;
pub mod vault;
pub mod view_kit;
pub mod wscript;
pub mod workbench;
