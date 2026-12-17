//! The Vault section end to end: the real `ferrum` in
//! scripted headless mode. Shared helpers in `vault_env`.

#[path = "vault_env/mod.rs"]
mod vault_env;

#[path = "vault_ui/entry.rs"]
mod entry;
#[path = "vault_ui/forms.rs"]
mod forms;
#[path = "vault_ui/hello.rs"]
mod hello;
#[path = "vault_ui/import.rs"]
mod import;
#[path = "vault_ui/instances.rs"]
mod instances;
#[path = "vault_ui/keyboard.rs"]
mod keyboard;
#[path = "vault_ui/keystore.rs"]
mod keystore;
#[path = "vault_ui/log.rs"]
mod log;
#[path = "vault_ui/migration.rs"]
mod migration;
#[path = "vault_ui/path_rules.rs"]
mod path_rules;
#[path = "vault_ui/protect.rs"]
mod protect;
#[path = "vault_ui/propose.rs"]
mod propose;
#[path = "vault_ui/quick.rs"]
mod quick;
#[path = "vault_ui/seal.rs"]
mod seal;
#[path = "vault_ui/section.rs"]
mod section;
#[path = "vault_ui/testing.rs"]
mod testing;
#[path = "vault_ui/unlock.rs"]
mod unlock;
