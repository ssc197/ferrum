//! Ferrum text engine.
//!
//! Headless and UI-free: a rope-backed [`Buffer`] with an undo tree, multi-cursor
//! [`SelectionSet`]s, VS Code style edit/movement [`commands`], bracket matching,
//! find/replace ([`search`](mod@search)) and the [operation log](oplog) every mutation
//! is recorded in (authors, groups, attribution, selective revert).
//!
//! Conventions:
//! - Every position is a **byte offset** into the UTF-8 text, always on a char boundary.
//! - [`Point`] is `(row, byte column)`.
//! - The rope only ever contains `\n` line breaks (and no `\r` at all): on load CRLF,
//!   a lone CR and LF are each one line break, as in VS Code; the dominant style is
//!   remembered and written for every line break on save.

pub mod bracket;
mod buffer;
pub mod chars;
pub mod commands;
pub mod hash;
mod history;
pub mod oplog;
pub mod save;
pub mod search;
mod selection;

pub use buffer::{
    Buffer, Checkpoint, EditError, Encoding, IndentStyle, RestoreError, LineEnding, LoadReport, LoadedText, Point, SaveSnapshot, TextEdit,
    UndoBranch, UndoResult, decode_bytes, decode_bytes_with_report,
};
pub use save::{CommitGate, CommitHook, FileStamp, Guard, SaveError, SaveOptions, WrittenBytes, save_temp_prefix};
pub use chars::{CharClass, byte_col_at_display_col, char_class, display_col};
pub use history::{EditKind, UndoNodeId};
pub use search::{Finder, SearchOptions, replace_all, replace_one, search};
pub use selection::{Bias, Selection, SelectionSet, map_offset};

pub use ropey::{Rope, RopeSlice};
