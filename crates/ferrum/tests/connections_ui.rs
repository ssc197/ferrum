//! The Connections section end to end: the real `ferrum` in
//! scripted headless mode. Shared helpers in `connections_env`.

#[path = "connections_env/mod.rs"]
mod connections_env;

#[path = "connections_ui/forms.rs"]
mod forms;
#[path = "connections_ui/import.rs"]
mod import;
#[path = "connections_ui/instances.rs"]
mod instances;
#[path = "connections_ui/keyboard.rs"]
mod keyboard;
#[path = "connections_ui/log.rs"]
mod log;
#[path = "connections_ui/section.rs"]
mod section;
#[path = "connections_ui/testing.rs"]
mod testing;
#[path = "connections_ui/vault.rs"]
mod vault;
