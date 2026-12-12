//! Measurement hooks for the typing-while-streaming work ("Typing
//! while an agent streams"): thread CPU of the last workbench paint and of its regions, and
//! the chat's layout work. Written by the paint, read by the script's `bench-type-busy`;
//! the cost is a few `clock_gettime` calls per frame.

use std::cell::Cell;

/// Thread CPU of the last `Workbench::paint` on this thread and of two of its regions (the
/// editor groups, the Secondary Side Bar), nanoseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct PaintCpu {
    pub total_ns: u64,
    pub editor_ns: u64,
    pub aux_ns: u64,
}

/// The chat's layout work (markdown parse + shaping + line layout) since the counter was
/// last taken: thread CPU, bytes laid out, layout calls.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChatLayout {
    pub ns: u64,
    pub bytes: u64,
    pub calls: u64,
}

thread_local! {
    pub static PAINT_CPU: Cell<PaintCpu> = const { Cell::new(PaintCpu { total_ns: 0, editor_ns: 0, aux_ns: 0 }) };
    pub static CHAT_LAYOUT: Cell<ChatLayout> = const { Cell::new(ChatLayout { ns: 0, bytes: 0, calls: 0 }) };
}

/// Add one layout of `bytes` that took `ns` of thread CPU.
pub fn note_chat_layout(ns: u64, bytes: usize) {
    CHAT_LAYOUT.with(|c| {
        let mut v = c.get();
        v.ns += ns;
        v.bytes += bytes as u64;
        v.calls += 1;
        c.set(v);
    });
}

/// The chat layout work since the last call (and reset).
pub fn take_chat_layout() -> ChatLayout {
    CHAT_LAYOUT.with(|c| c.replace(ChatLayout::default()))
}
