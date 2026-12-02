//! The symbols (icon) font as a component. Without the
//! bundled font the editor takes it from the install directory or the component store. Only a file
//! that passes `read_verified` against the entry built into the executable is ever handed to the
//! text system; a refused copy is logged (never its contents) and the next candidate is tried.
//!
//! Two readers, neither on the UI thread: the loader of `ferrum_gfx::fonts::set_symbols_loader`
//! runs on the fonts thread at startup, and [`spawn_live_read`] reads for the live add after a
//! download on a short-lived thread that answers on a channel and wakes the UI. Nothing is polled.

use super::{entry, located};
use crossbeam_channel::Receiver;
use ferrum_components::store::{VerifyError, read_verified};
use std::sync::Arc;

pub const ID: &str = "symbols-font";

/// The first candidate that verifies, or `None` (no entry, no candidate, or all refused). Every
/// refusal other than `Missing` is a warning, so a damaged copy in the install directory never
/// hides a good one in the store.
pub fn read_first() -> Option<Vec<u8>> {
    let e = entry(ID)?;
    for (place, path) in located(ID) {
        match read_verified(&path, e) {
            Ok(bytes) => return Some(bytes),
            Err(VerifyError::Missing) => {}
            Err(err) => log::warn!("{ID}: the copy in the {place}: {}", err.message()),
        }
    }
    None
}

/// Registers the loader. Call after `components::init` and before anything builds a text system
/// (the loader of a later call is ignored by the renderer).
pub fn install_loader() {
    ferrum_gfx::fonts::set_symbols_loader(Box::new(read_first));
}

/// Reads and verifies the font on a short-lived thread; the answer comes on the returned channel
/// and `waker` is called after it is sent.
pub fn spawn_live_read(waker: Arc<dyn Fn() + Send + Sync>) -> Option<Receiver<Option<Vec<u8>>>> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let spawned = std::thread::Builder::new().name("ferrum-components-font".into()).spawn(move || {
        let _ = tx.send(read_first());
        waker();
    });
    match spawned {
        Ok(_) => Some(rx),
        Err(e) => {
            log::warn!("{ID}: could not start the thread that reads the font: {e}");
            None
        }
    }
}
