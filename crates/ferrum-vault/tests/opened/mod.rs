//! A save carries `based_on`, the digest of the entry its form opened on. The
//! suites written before it send their saves as a form opened on the files as they are (no
//! outside edit in between, as the app's snapshot then holds them): [`opened`] fills it in when
//! the command left it None. A test of the refusal itself sets it and is left alone.

use std::path::Path;

use ferrum_vault::model::Connections;
use ferrum_vault::seal;
use ferrum_vault::service::Command;
use ferrum_vault::store::{DIR_NAME, LEGACY_DIR_NAME};

pub fn opened(cfg: &Path, mut c: Command) -> Command {
    // read only (no directory made or moved): the vault's directory, else the legacy one
    let files = || -> Connections {
        [DIR_NAME, LEGACY_DIR_NAME].iter().find_map(|d| std::fs::read(cfg.join(d).join("connections.json")).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    };
    match &mut c {
        Command::SaveInstance { instance, based_on: b @ None, .. } => *b = files().instance(&instance.reference()).map(seal::instance_digest),
        Command::SaveTemplate { template, based_on: b @ None, replaces: Some(_), .. } => *b = files().template(&template.name).map(seal::template_digest),
        _ => {}
    }
    c
}
