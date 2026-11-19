//! Document load / save / stat (the `OpenFs` channel).
//!
//! Load: the same checks the local loader makes (`safe_read`: regular files only, opened
//! non-blocking, symlinks followed, size cap re-checked while reading; binary refused),
//! streamed in 256 KiB chunks on a thread of its own with `send_blocking`, so the server
//! never holds more than one window of a 200 MB file and a slow client slows the read.
//! Save: the client sends the LF-normalized UTF-8 text plus encoding and line ending; the
//! server rebuilds a `SaveSnapshot` and calls the existing atomic save
//! then reports the new stamp.

use crate::conv::{eol_in, encoding_in, stamp_of};
use crate::host::{Cx, Service};
use ferrum_remote_proto::msg::{self, EncodingW, Msg, SaveFailKind, code};
use ferrum_remote_proto::wire::Bytes;
use ferrum_remote_proto::{Link, RemotePath};
use ferrum_workspace::safe_read::{ReadError, ReadPolicy, Symlinks, check_regular};
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Same cap as the local document store.
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const CHUNK: usize = 256 * 1024;
const MAX_PENDING_SAVES: usize = 8;

struct PendingSave {
    path: RemotePath,
    encoding: EncodingW,
    eol: msg::EolW,
    overwrite_readonly: bool,
    create_parents: bool,
    total: u64,
    buf: Vec<u8>,
}

#[derive(Default)]
pub struct Fs {
    cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    saves: HashMap<u64, PendingSave>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_error(e: &ReadError) -> (u16, String) {
    match e {
        ReadError::NotFound => (code::NOT_FOUND, e.to_string()),
        ReadError::TooLarge { .. } => (code::TOO_LARGE, e.to_string()),
        ReadError::NotRegular(_) => (code::NOT_REGULAR, e.to_string()),
        ReadError::SymlinkRefused | ReadError::OutsideRoots(_) => (code::REFUSED, e.to_string()),
        _ => (code::IO, e.to_string()),
    }
}

pub fn detect_encoding(head: &[u8]) -> EncodingW {
    if head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        EncodingW::Utf8Bom
    } else if head.starts_with(&[0xFF, 0xFE]) {
        EncodingW::Utf16Le
    } else if head.starts_with(&[0xFE, 0xFF]) {
        EncodingW::Utf16Be
    } else {
        EncodingW::Utf8
    }
}

/// The local loader's binary rule: a NUL in the first 8000 bytes, unless UTF-16 BOM.
pub fn looks_binary(head: &[u8]) -> bool {
    let head = &head[..head.len().min(8000)];
    let utf16 = head.starts_with(&[0xff, 0xfe]) || head.starts_with(&[0xfe, 0xff]);
    !utf16 && head.contains(&0)
}

fn load(link: Link, chan: u32, id: u64, path: RemotePath, max: u64, cancel: Arc<AtomicBool>) {
    let err = |c: u16, m: String| {
        link.send(chan, &Msg::Error(msg::Error { id, code: c, message: m }));
    };
    let p = path.to_native();
    let max = max.clamp(1, MAX_FILE_BYTES);
    let policy = ReadPolicy { max_bytes: max, symlinks: Symlinks::Follow };
    if let Err(e) = check_regular(&p, &policy) {
        let (c, m) = read_error(&e);
        return err(c, m);
    }
    let mut f = match ferrum_platform::fsx::open_read(&p, false) {
        Ok(f) => f,
        Err(e) => return err(if e.kind() == std::io::ErrorKind::NotFound { code::NOT_FOUND } else { code::IO }, e.to_string()),
    };
    let md = match f.metadata() {
        Ok(m) => m,
        Err(e) => return err(code::IO, e.to_string()),
    };
    if !md.is_file() || !ferrum_platform::fsid::is_disk_file(&f).unwrap_or(false) {
        return err(code::NOT_REGULAR, "not a regular file".into());
    }
    if md.len() > max {
        return err(code::TOO_LARGE, format!("file is too large ({} bytes, limit {max})", md.len()));
    }
    let mut buf = vec![0u8; CHUNK];
    let mut first = Vec::new();
    // First chunk (binary / BOM decision needs up to 8000 bytes).
    while first.len() < 8000 {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => first.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return err(code::IO, e.to_string()),
        }
    }
    if looks_binary(&first) {
        return err(
            code::BINARY,
            "The file is not displayed in the text editor because it is either binary or uses an unsupported text encoding.".into(),
        );
    }
    let readonly = crate::env::readonly(&p, &md);
    if !link.send_blocking(
        chan,
        &Msg::DocHead(msg::DocHead { id, stamp: stamp_of(&md), size: md.len(), encoding: detect_encoding(&first), readonly }),
    ) {
        return;
    }
    let mut total = first.len() as u64;
    if !first.is_empty() && !link.send_blocking(chan, &Msg::DocData(msg::DocData { id, bytes: Bytes(first) })) {
        return;
    }
    loop {
        if cancel.load(Ordering::SeqCst) {
            return err(code::CANCELLED, "cancelled".into());
        }
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return err(code::IO, e.to_string()),
        };
        total += n as u64;
        if total > max {
            return err(code::TOO_LARGE, format!("file grew past the limit of {max} bytes while reading"));
        }
        if !link.send_blocking(chan, &Msg::DocData(msg::DocData { id, bytes: Bytes(buf[..n].to_vec()) })) {
            return;
        }
    }
    link.send(chan, &Msg::DocEnd(msg::DocEnd { id }));
}

fn save(link: Link, chan: u32, id: u64, s: PendingSave) {
    let fail = |kind: SaveFailKind, message: String| {
        link.send(chan, &Msg::DocSaveFailed(msg::DocSaveFailed { id, kind, message }));
    };
    let text = match String::from_utf8(s.buf) {
        Ok(t) => t,
        Err(_) => return fail(SaveFailKind::Other, "the text sent for saving is not valid UTF-8".into()),
    };
    let path = s.path.to_native();
    if s.create_parents
        && let Some(parent) = path.parent()
        && !parent.exists()
    {
        let _ = std::fs::create_dir_all(parent);
    }
    let snap = ferrum_text::SaveSnapshot {
        rope: ferrum_text::Rope::from_str(&text),
        line_ending: eol_in(s.eol),
        encoding: encoding_in(s.encoding),
        path: path.clone(),
        state_id: 0,
    };
    drop(text);
    let opts = ferrum_text::SaveOptions::new().with_overwrite_readonly(s.overwrite_readonly);
    match snap.write_with(&opts) {
        Ok(()) => match std::fs::metadata(&path) {
            Ok(md) => {
                link.send(chan, &Msg::DocSaved(msg::DocSaved { id, stamp: stamp_of(&md) }));
            }
            Err(e) => fail(SaveFailKind::Other, e.to_string()),
        },
        Err(e) => match e.downcast_ref::<ferrum_text::SaveError>() {
            Some(ferrum_text::SaveError::ReadOnly { .. }) => fail(SaveFailKind::ReadOnly, format!("{e:#}")),
            Some(ferrum_text::SaveError::LossyEncoding { .. }) => fail(SaveFailKind::Lossy, format!("{e:#}")),
            _ => fail(SaveFailKind::Other, format!("{e:#}")),
        },
    }
}

impl Service for Fs {
    fn on_msg(&mut self, cx: &Cx, m: Msg) {
        match m {
            Msg::DocLoad(q) => {
                let cancel = Arc::new(AtomicBool::new(false));
                lock(&self.cancels).insert(q.id, cancel.clone());
                let (link, chan, cancels) = (cx.link.clone(), cx.chan, self.cancels.clone());
                let spawned = std::thread::Builder::new().name("ferrum-doc-load".into()).spawn(move || {
                    load(link, chan, q.id, q.path, q.max_bytes, cancel);
                    lock(&cancels).remove(&q.id);
                });
                if let Err(e) = spawned {
                    cx.error(q.id, code::BUSY, e.to_string());
                }
            }
            Msg::Cancel(c) => {
                if let Some(f) = lock(&self.cancels).get(&c.id) {
                    f.store(true, Ordering::SeqCst);
                }
                self.saves.remove(&c.id);
            }
            Msg::DocSaveBegin(b) => {
                if self.saves.len() >= MAX_PENDING_SAVES {
                    return cx.error(b.id, code::BUSY, "too many saves in progress");
                }
                if b.total_len > MAX_FILE_BYTES {
                    return cx.error(b.id, code::TOO_LARGE, "document too large to save");
                }
                self.saves.insert(
                    b.id,
                    PendingSave {
                        path: b.path,
                        encoding: b.encoding,
                        eol: b.eol,
                        overwrite_readonly: b.overwrite_readonly,
                        create_parents: b.create_parents,
                        total: b.total_len,
                        buf: Vec::with_capacity((b.total_len as usize).min(64 * 1024 * 1024)),
                    },
                );
            }
            Msg::DocSaveData(d) => {
                let over = match self.saves.get_mut(&d.id) {
                    Some(s) => {
                        s.buf.extend_from_slice(&d.text.0);
                        s.buf.len() as u64 > s.total
                    }
                    None => false,
                };
                if over {
                    self.saves.remove(&d.id);
                    cx.error(d.id, code::INVALID, "more data than announced");
                }
            }
            Msg::DocSaveCommit(c) => {
                let Some(s) = self.saves.remove(&c.id) else {
                    return cx.error(c.id, code::INVALID, "no such save");
                };
                let (link, chan) = (cx.link.clone(), cx.chan);
                if let Err(e) = std::thread::Builder::new().name("ferrum-doc-save".into()).spawn(move || save(link, chan, c.id, s)) {
                    cx.error(c.id, code::BUSY, e.to_string());
                }
            }
            Msg::Stat(s) => {
                let stamp = std::fs::metadata(s.path.to_native()).ok().map(|m| stamp_of(&m));
                cx.send(msg::StatReply { id: s.id, stamp });
            }
            other => {
                if let Some(id) = other.request_id() {
                    cx.error(id, code::UNSUPPORTED, format!("{} is not a document request", other.name()));
                }
            }
        }
    }

    fn on_wake(&mut self, _cx: &Cx) {}

    fn shutdown(&mut self, _cx: &Cx) {
        for f in lock(&self.cancels).values() {
            f.store(true, Ordering::SeqCst);
        }
    }
}
