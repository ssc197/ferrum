//! Multi-replica convergence model test of the merge engine.
//!
//! 2 to 5 replicas, each a real `Buffer` in shared mode, and a simulated host that relays
//! in its storage order: every guest sends its local ops with its


//! acknowledgement, the host integrates and relays everyone else's ops, announces floors
//! computed from the acknowledgements, and a replica may join late from a snapshot
//! and the graph tail. Some guests ignore floor announcements, so replicas run at
//! different floors. Local edits: typing, delete, backspace, replace, multi-cursor
//! bursts, pastes up to 100 KiB, undo, redo, branch switches, atomic hold + restore or
//! commit.
//!
//! After every delivery: `debug_check()` and `replay(base, log) == text` on the receiver.
//! At quiescence: every text equal, and equal to the reference implementation
//! (`merge_ref`, per unit, independent of `merge.rs`) run over the host's complete graph
//! (when it has at most `REF_CAP` units; larger graphs, from big pastes, are compared
//! between replicas only, and counted).
//!
//! A seed generates a list of abstract steps; on failure the steps are minimised (steps
//! removed while it still fails) and the seed and the minimised trace are printed.
//! Seeds: `FERRUM_MERGE_SEEDS` (default 20 000); the ignored soak runs 1 000 000.

mod merge_ref;

use ferrum_text::commands::{self as c, EditConfig};
use ferrum_text::oplog::{DocKey, Op, OpId, OpSink, replay};
use ferrum_text::{Buffer, Selection, SelectionSet};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};

/// Every committed op of one buffer, in log order (what a journal receives).
#[derive(Clone, Default)]
struct Collect(Arc<Mutex<Vec<Op>>>);
impl OpSink for Collect {
    fn committed(&mut self, _doc: DocKey, ops: &[Op]) {
        self.0.lock().unwrap().extend_from_slice(ops);
    }
}

/// A buffer with a sink attached from the start.
fn sinked(text: &str) -> (Buffer, Collect) {
    let mut b = Buffer::from_str(text);
    let c = Collect::default();
    b.set_op_sink(Some(Box::new(c.clone())));
    (b, c)
}

const REF_CAP: u64 = 3000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    /// `lo + below(span)` chars.
    fn word_of(&mut self, lo: usize, span: usize) -> String {
        let n = lo + self.below(span);
        self.word(n)
    }

    fn word(&mut self, n: usize) -> String {
        (0..n)
            .map(|_| match self.below(20) {
                0 => '\n',
                1 => 'é',
                2 => ' ',
                _ => (b'a' + self.below(26) as u8) as char,
            })
            .collect()
    }
}

fn seeds(var: &str, default: u64) -> u64 {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// One abstract step. Replica and guest numbers are taken modulo the current counts,
/// positions modulo the current length, so a step list stays executable when steps are
/// removed (minimisation).
#[derive(Clone, Debug)]
enum Step {
    Type { r: usize, at: u32, text: String },
    Delete { r: usize, at: u32, n: usize, backward: bool },
    Replace { r: usize, at: u32, n: u32, text: String },
    Multi { r: usize, ats: Vec<u32>, text: String },
    Paste { r: usize, at: u32, bytes: usize },
    Undo { r: usize },
    Redo { r: usize },
    Branch { r: usize, i: usize },
    Atomic { r: usize, at: u32, text: String, restore: bool },
    /// Guest `g` sends its local ops and its acknowledgement.
    Send { g: usize },
    /// The host integrates the first `k` messages from guest `g`.
    HostRecv { g: usize, k: usize },
    /// The host relays to guest `g` what it has not sent it yet.
    Relay { g: usize },
    /// Guest `g` integrates the first `k` messages from the host.
    GuestRecv { g: usize, k: usize },
    /// The host computes and announces a floor.
    Floor,
    /// A guest joins from a snapshot + tail.
    Join { follows_floors: bool },
}

struct Guest {
    buf: Buffer,
    sink: Collect,
    base: String,
    up: VecDeque<(Vec<Op>, u64)>,
    down: VecDeque<(Vec<Op>, u64, Option<OpId>)>,
    sent: u64,
    acked: u64,
    upto: u64,
    follows_floors: bool,
}

struct Sim {
    base: String,
    host: Buffer,
    host_sink: Collect,
    guests: Vec<Guest>,
    /// The host's complete graph in storage order (recorded before floors drop runs).
    all: Vec<Op>,
    floor: Option<OpId>,
    max_guests: usize,
    cfg: EditConfig,
    stats: Stats,
}

#[derive(Default, Clone, Copy)]
struct Stats {
    remote_ops: u64,
    slow_seen: u64,
    floors: u64,
    joins: u64,
    max_records: usize,
}

/// `debug_check`, and the text is the base with every op the log committed (delivered
/// to the sink) and the pending ones replayed.
fn check_replica(b: &mut Buffer, sink: &Collect, base: &str, who: &str) -> Result<(), String> {
    b.debug_check().map_err(|e| format!("{who}: debug_check: {e}"))?;
    b.flush_ops();
    let mut ops = sink.0.lock().unwrap().clone();
    ops.extend(b.ops_from(b.committed_ops()).map_err(|e| format!("{who}: pending ops: {e}"))?);
    let r = replay(base, &ops).map_err(|e| format!("{who}: replay: {e:?}"))?;
    if r != b.text().as_str() {
        return Err(format!("{who}: replay of the log differs from the text"));
    }
    Ok(())
}

impl Sim {
    fn new(base: &str, n_guests: usize, max_guests: usize, follows: &[bool]) -> Sim {
        let (mut host, host_sink) = sinked(base);
        host.collab_begin().unwrap();
        let mut guests = Vec::new();
        for &follows_floors in &follows[..n_guests] {
            let (mut b, sink) = sinked(base);
            b.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
            guests.push(Guest { buf: b, sink, base: base.to_string(), up: VecDeque::new(), down: VecDeque::new(), sent: 0, acked: 0, upto: 0, follows_floors });
        }
        Sim { base: base.to_string(), host, host_sink, guests, all: Vec::new(), floor: None, max_guests, cfg: EditConfig::default(), stats: Stats::default() }
    }

    fn replicas(&self) -> usize {
        1 + self.guests.len()
    }

    fn buf(&mut self, r: usize) -> &mut Buffer {
        let r = r % self.replicas();
        if r == 0 { &mut self.host } else { &mut self.guests[r - 1].buf }
    }

    fn at(b: &Buffer, v: u32) -> usize {
        b.clip_offset(v as usize % (b.len_bytes() + 1))
    }

    fn record(&mut self) {
        let n = self.host.collab_index();
        let have = self.all.len() as u64;
        if n > have {
            let ops = self.host.collab_ops_since(have).expect("recorded before any floor drop");
            self.all.extend(ops);
        }
    }

    fn step(&mut self, s: &Step) -> Result<(), String> {
        let cfg = self.cfg.clone();
        match s {
            Step::Type { r, at, text } => {
                let b = self.buf(*r);
                let mut sels = SelectionSet::cursor(Self::at(b, *at));
                for ch in text.chars() {
                    c::insert_text(b, &mut sels, &ch.to_string(), &cfg);
                }
            }
            Step::Delete { r, at, n, backward } => {
                let b = self.buf(*r);
                let mut sels = SelectionSet::cursor(Self::at(b, *at));
                for _ in 0..*n {
                    if *backward { c::backspace(b, &mut sels, &cfg) } else { c::delete_forward(b, &mut sels) }
                }
            }
            Step::Replace { r, at, n, text } => {
                let b = self.buf(*r);
                let a = Self::at(b, *at);
                let e = b.clip_offset((a + *n as usize).min(b.len_bytes()));
                let mut sels = SelectionSet::single(Selection::new(a, e));
                c::insert_text(b, &mut sels, text, &cfg);
            }
            Step::Multi { r, ats, text } => {
                let b = self.buf(*r);
                let sel: Vec<Selection> = ats.iter().map(|v| Selection::cursor(Self::at(b, *v))).collect();
                let mut sels = SelectionSet::from_vec(sel, 0);
                for ch in text.chars() {
                    c::insert_text(b, &mut sels, &ch.to_string(), &cfg);
                }
            }
            Step::Paste { r, at, bytes } => {
                let b = self.buf(*r);
                let a = Self::at(b, *at);
                let line = "pasted text line, 0123456789 abcdefghijklmnopqrstuvwxyz\n";
                let t: String = line.repeat(bytes / line.len() + 1)[..*bytes].to_string();
                b.edit(&[(a..a, t)]);
            }
            Step::Undo { r } => {
                self.buf(*r).undo();
            }
            Step::Redo { r } => {
                self.buf(*r).redo();
            }
            Step::Branch { r, i } => {
                let b = self.buf(*r);
                let n = b.undo_branches().len();
                if n > 0 {
                    b.switch_branch(i % n);
                }
            }
            Step::Atomic { r, at, text, restore } => {
                let b = self.buf(*r);
                let cp = b.begin_atomic();
                let mut sels = SelectionSet::cursor(Self::at(b, *at));
                for ch in text.chars() {
                    c::insert_text(b, &mut sels, &ch.to_string(), &cfg);
                }
                // Nothing travels while the hold is open.
                if !b.collab_take_local().is_empty() {
                    return Err("ops were taken while an atomic hold is open".into());
                }
                if *restore {
                    b.restore(&cp).map_err(|e| format!("restore: {e:?}"))?;
                } else {
                    b.commit(&cp);
                }
            }
            Step::Send { g } => {
                if self.guests.is_empty() {
                    return Ok(());
                }
                let gi = g % self.guests.len();
                let x = &mut self.guests[gi];
                let ops = x.buf.collab_take_local();
                x.up.push_back((ops, x.upto));
            }
            Step::HostRecv { g, k } => {
                if self.guests.is_empty() {
                    return Ok(());
                }
                let gi = g % self.guests.len();
                for _ in 0..*k {
                    let Some((ops, ack)) = self.guests[gi].up.pop_front() else { break };
                    let before = self.host.collab_stats();
                    self.host.apply_remote(&ops).map_err(|e| format!("host integrating guest {gi}: {e}"))?;
                    let after = self.host.collab_stats();
                    self.stats.remote_ops += ops.len() as u64;
                    if after.walker_records > 0 && before.walker_records == 0 {
                        self.stats.slow_seen += 1;
                    }
                    self.stats.max_records = self.stats.max_records.max(after.walker_records);
                    self.guests[gi].acked = self.guests[gi].acked.max(ack);
                    check_replica(&mut self.host, &self.host_sink, &self.base, "host")?;
                }
            }
            Step::Relay { g } => {
                if self.guests.is_empty() {
                    return Ok(());
                }
                let gi = g % self.guests.len();
                let n = self.host.collab_index();
                let from = self.guests[gi].sent;
                let rep = self.guests[gi].buf.replica();
                let ops: Vec<Op> =
                    self.host.collab_ops_since(from).map_err(|e| format!("relay: {e}"))?.into_iter().filter(|o| o.id.replica != rep).collect();
                let floor = self.floor;
                let x = &mut self.guests[gi];
                x.down.push_back((ops, n, floor));
                x.sent = n;
            }
            Step::GuestRecv { g, k } => {
                if self.guests.is_empty() {
                    return Ok(());
                }
                let gi = g % self.guests.len();
                for _ in 0..*k {
                    let x = &mut self.guests[gi];
                    let Some((ops, upto, floor)) = x.down.pop_front() else { break };
                    let before = x.buf.collab_stats();
                    x.buf.apply_remote(&ops).map_err(|e| format!("guest {gi} integrating: {e}"))?;
                    let after = x.buf.collab_stats();
                    self.stats.remote_ops += ops.len() as u64;
                    if after.walker_records > 0 && before.walker_records == 0 {
                        self.stats.slow_seen += 1;
                    }
                    self.stats.max_records = self.stats.max_records.max(after.walker_records);
                    if let Some(f) = floor
                        && x.follows_floors
                    {
                        x.buf.collab_set_floor(f).map_err(|e| format!("guest {gi} floor: {e}"))?;
                    }
                    x.upto = upto;
                    check_replica(&mut x.buf, &x.sink, &x.base, &format!("guest {gi}"))?;
                }
            }
            Step::Floor => {
                self.record();
                let n = self.host.collab_index();
                let stable = self.guests.iter().map(|g| g.acked).min().unwrap_or(n);
                if let Some(f) = self.host.collab_floor_candidate(stable)
                    && Some(f) != self.floor
                {
                    self.host.collab_set_floor(f).map_err(|e| format!("host floor: {e}"))?;
                    self.floor = Some(f);
                    self.stats.floors += 1;
                    check_replica(&mut self.host, &self.host_sink, &self.base, "host after floor")?;
                }
            }
            Step::Join { follows_floors } => {
                if self.guests.len() >= self.max_guests {
                    return Ok(());
                }
                self.record();
                let n = self.host.collab_index();
                let text = self.host.text();
                let (floor, fc, tail) = self.host.collab_tail();
                let (mut b, sink) = sinked(&text);
                b.collab_begin_from(floor, fc, &tail).map_err(|e| format!("join: {e}"))?;
                check_replica(&mut b, &sink, &text, "joined guest")?;
                self.guests.push(Guest { buf: b, sink, base: text, up: VecDeque::new(), down: VecDeque::new(), sent: n, acked: n, upto: n, follows_floors: *follows_floors });
                self.stats.joins += 1;
            }
        }
        Ok(())
    }

    /// Deliver everything until nothing moves; then compare.
    fn quiesce(&mut self) -> Result<Option<bool>, String> {
        for _round in 0..8 {
            let g = self.guests.len();
            for i in 0..g {
                self.step(&Step::Send { g: i })?;
                self.step(&Step::HostRecv { g: i, k: usize::MAX })?;
            }
            for i in 0..g {
                self.step(&Step::Relay { g: i })?;
                self.step(&Step::GuestRecv { g: i, k: usize::MAX })?;
            }
            self.step(&Step::Floor)?;
        }
        let ht = self.host.text();
        for (i, g) in self.guests.iter().enumerate() {
            if g.buf.text() != ht {
                return Err(format!("guest {i} text {:?} != host text {ht:?}", g.buf.text()));
            }
        }
        self.record();
        let units: u64 = self.all.iter().map(|o| o.len).sum();
        if units > REF_CAP {
            return Ok(Some(false));
        }
        let r = merge_ref::reference_text(&self.base, &self.all).map_err(|e| format!("reference: {e}"))?;
        if r != ht {
            return Err(format!("reference text {r:?} != replicas' text {ht:?}"));
        }
        Ok(Some(true))
    }
}

fn gen_steps(rng: &mut Rng) -> (String, usize, usize, Vec<bool>, Vec<Step>) {
    let base = ["", "x", "hello world\n", "fn main() {\n    let a = 1;\n}\n", "αβγ δεζ\n"][rng.below(5)].to_string();
    let n_guests = 1 + rng.below(3);
    let max_guests = n_guests + rng.below(2);
    let follows: Vec<bool> = (0..max_guests).map(|_| rng.below(10) < 7).collect();
    let n = 10 + rng.below(50);
    let mut steps = Vec::with_capacity(n);
    for _ in 0..n {
        let r = rng.below(6);
        let g = rng.below(5);
        let at = rng.next() as u32;
        let s = match rng.below(40) {
            0..=6 => Step::Type { r, at, text: rng.word_of(1, 4) },
            7..=9 => Step::Delete { r, at, n: 1 + rng.below(3), backward: rng.below(2) == 0 },
            10 => Step::Replace { r, at, n: rng.below(6) as u32, text: rng.word_of(0, 4) },
            11 => Step::Multi { r, ats: (0..2 + rng.below(3)).map(|_| rng.next() as u32).collect(), text: rng.word_of(1, 3) },
            12 if rng.below(25) == 0 => Step::Paste { r, at, bytes: 1 + rng.below(100 << 10) },
            12 => Step::Paste { r, at, bytes: 1 + rng.below(200) },
            13 | 14 => Step::Undo { r },
            15 => Step::Redo { r },
            16 => Step::Branch { r, i: rng.below(3) },
            17 => Step::Atomic { r, at, text: rng.word_of(1, 3), restore: rng.below(2) == 0 },
            18..=23 => Step::Send { g },
            24..=27 => Step::HostRecv { g, k: 1 + rng.below(3) },
            28..=31 => Step::Relay { g },
            32..=35 => Step::GuestRecv { g, k: 1 + rng.below(3) },
            36 | 37 => Step::Floor,
            _ => Step::Join { follows_floors: rng.below(10) < 7 },
        };
        steps.push(s);
    }
    (base, n_guests, max_guests, follows, steps)
}

/// Run a step list; `Err` on any failure (panics included).
fn run(base: &str, n_guests: usize, max_guests: usize, follows: &[bool], steps: &[Step]) -> Result<(Option<bool>, Stats), String> {
    let r = catch_unwind(AssertUnwindSafe(|| {
        let mut sim = Sim::new(base, n_guests, max_guests, follows);
        for (i, s) in steps.iter().enumerate() {
            sim.step(s).map_err(|e| format!("step {i} {s:?}: {e}"))?;
        }
        let checked = sim.quiesce()?;
        Ok((checked, sim.stats))
    }));
    match r {
        Ok(r) => r,
        Err(p) => Err(format!(
            "panic: {}",
            p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
        )),
    }
}

/// Remove steps while the run still fails.
fn minimise(base: &str, n_guests: usize, max_guests: usize, follows: &[bool], mut steps: Vec<Step>) -> Vec<Step> {
    let mut chunk = steps.len() / 2;
    while chunk >= 1 {
        let mut i = 0;
        while i < steps.len() {
            let mut t = steps.clone();
            t.drain(i..(i + chunk).min(steps.len()));
            if run(base, n_guests, max_guests, follows, &t).is_err() {
                steps = t;
            } else {
                i += chunk;
            }
        }
        chunk /= 2;
    }
    steps
}

fn model(n_seeds: u64, first: u64) {
    // FERRUM_MERGE_VERBOSE=1 keeps panic messages and backtraces (no minimising quiet).
    let verbose = std::env::var("FERRUM_MERGE_VERBOSE").is_ok();
    let prev = std::panic::take_hook();
    if !verbose {
        std::panic::set_hook(Box::new(|_| {}));
    }
    let mut tot = Stats::default();
    let (mut checked, mut big) = (0u64, 0u64);
    let mut failure = None;
    for seed in first..first + n_seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (base, ng, mg, follows, steps) = gen_steps(&mut rng);
        match run(&base, ng, mg, &follows, &steps) {
            Ok((ref_checked, st)) => {
                match ref_checked {
                    Some(true) => checked += 1,
                    _ => big += 1,
                }
                tot.remote_ops += st.remote_ops;
                tot.slow_seen += st.slow_seen;
                tot.floors += st.floors;
                tot.joins += st.joins;
                tot.max_records = tot.max_records.max(st.max_records);
            }
            Err(e) if verbose => {
                failure = Some(format!("seed {seed}: {e}"));
                break;
            }
            Err(e) => {
                let min = minimise(&base, ng, mg, &follows, steps.clone());
                let again = run(&base, ng, mg, &follows, &min).err().unwrap_or_default();
                failure = Some(format!(
                    "seed {seed}: {e}\nbase {base:?}, {ng} guests (max {mg}), follows floors {follows:?}\nminimised trace ({} of {} steps): {min:#?}\nminimised failure: {again}",
                    min.len(),
                    steps.len()
                ));
                break;
            }
        }
    }
    std::panic::set_hook(prev);
    if let Some(f) = failure {
        panic!("{f}");
    }
    eprintln!(
        "merge model: {n_seeds} seeds; reference compared on {checked}, replicas only on {big} (graph > {REF_CAP} units); {} remote ops integrated, walker built {} times, {} floors, {} late joins, at most {} walker records",
        tot.remote_ops, tot.slow_seen, tot.floors, tot.joins, tot.max_records
    );
}

#[test]
fn replicas_converge_to_the_reference() {
    model(seeds("FERRUM_MERGE_SEEDS", 20_000), seeds("FERRUM_MERGE_FIRST", 1));
}

#[test]
#[ignore = "soak: 1 000 000 seeds"]
fn replicas_converge_soak() {
    model(seeds("FERRUM_MERGE_SOAK_SEEDS", 1_000_000), 1_000_000);
}

/// Real buffers: two (or three) replicas type words at the same place concurrently, one
/// op per typed char, forward (caret after each char) or backward (caret staying before
/// what was typed); after the exchange every replica holds every word whole.
#[test]
fn concurrent_words_never_interleave_in_buffers() {
    let words = ["hello", "WORLD", "12345"];
    for dirs in 0..8u32 {
        for n in [2usize, 3] {
            let base = "<>\n";
            let (mut host, _hs) = sinked(base);
            host.collab_begin().unwrap();
            let mut guests: Vec<Buffer> = (1..n)
                .map(|_| {
                    let mut b = Buffer::from_str(base);
                    b.collab_begin_from(None, base.chars().count() as u64, &[]).unwrap();
                    b
                })
                .collect();
            let mut outs: Vec<Vec<Op>> = vec![Vec::new(); n];
            for (r, w) in words.iter().take(n).enumerate() {
                let backward = dirs >> r & 1 == 1;
                let b = if r == 0 { &mut host } else { &mut guests[r - 1] };
                let chars: Vec<char> = w.chars().collect();
                for k in 0..chars.len() {
                    let (at, ch) = if backward { (1, chars[chars.len() - 1 - k]) } else { (1 + k, chars[k]) };
                    b.edit(&[(at..at, ch.to_string())]);
                    // One UI turn per char: one op each.
                    if r > 0 {
                        outs[r].extend(b.collab_take_local());
                    } else {
                        b.collab_index();
                    }
                }
            }
            // The host integrates every guest, then relays everything to every guest.
            for out in outs.iter().skip(1) {
                host.apply_remote(out).unwrap();
            }
            for (gi, g) in guests.iter_mut().enumerate() {
                let rep = g.replica();
                let ops: Vec<Op> = host.collab_ops_since(0).unwrap().into_iter().filter(|o| o.id.replica != rep).collect();
                g.apply_remote(&ops).unwrap_or_else(|e| panic!("guest {gi}: {e}"));
                assert_eq!(g.text(), host.text(), "directions {dirs:03b}");
            }
            let t = host.text();
            for w in words.iter().take(n) {
                assert!(t.contains(w), "directions {dirs:03b}, {n} replicas: {t:?} interleaves {w:?}");
            }
        }
    }
}
