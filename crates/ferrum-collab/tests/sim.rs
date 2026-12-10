//! The simulated session: one `HostDoc` and up to 7 `GuestDoc`s,
//! each over a real `Buffer`, driven through its API end to end, over the simulated network
//! of `common` (seeded delays, connection drops that lose everything in flight, and on some
//! runs a hostile network that duplicates and reorders messages within a link).
//!
//! A seed draws: the number of guests (1 to 7), read-only guests (they type anyway: the host
//! must never apply it), at most one guest that never acknowledges (the window bound must
//! resync it, nobody else), late joins, random typing / deletes / pastes (some over the
//! op-split size) / undo / redo / caret moves on every participant, host saves, connection
//! drops and resumes (with ops in flight and typed in the turn of the drop), host buffer
//! replacements, corrupted convergence hashes, guests closing and reopening.
//!
//! At quiescence (faults off, everyone reconnected and acknowledging, one more host
//! keystroke): every text equals the host's and every buffer passes `debug_check`; every
//! graph is empty (the floors advanced); every guest's dirty flag equals the host's, dirty
//! and after a save; every participant sees every other's caret exactly (not on hostile
//! runs: a reordered presence can be the last one); convergence failures are only the
//! injected ones; the bounds held throughout (messages, op text, presence, graph).
//!
//! `FERRUM_SIM_SEEDS` (default 5 000) and `FERRUM_SIM_FIRST` choose the seeds;
//! `FERRUM_SIM_SEED` runs one. A failure prints the seed and its configuration.

mod common;

use common::{Rng, World};
use ferrum_collab::sync::{GuestId, Limits, ResyncReason};
use ferrum_text::{Buffer, TextEdit};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Clone, Debug)]
struct Cfg {
    readonly: Vec<bool>,
    never_ack: Option<GuestId>,
    hostile: bool,
    faults: bool,
    split: bool,
    steps: u64,
    max_delay: u64,
}

fn cfg(rng: &mut Rng) -> Cfg {
    let n = 1 + rng.below(7) as usize;
    let readonly: Vec<bool> = (0..n).map(|_| rng.chance(150)).collect();
    let never_ack = rng.chance(200).then(|| 1 + rng.below(n as u64) as GuestId).filter(|g| !readonly[*g as usize - 1]);
    Cfg { readonly, never_ack, hostile: rng.chance(150) && std::env::var("FERRUM_SIM_NOHOSTILE").is_err(), faults: rng.chance(700), split: rng.chance(200), steps: 150 + rng.below(250), max_delay: 1 + rng.below(8) }
}

#[derive(Default, Debug)]
struct Totals {
    seeds: u64,
    replicas: u64,
    local_edits: u64,
    sent: u64,
    lost: u64,
    duplicated: u64,
    reordered: u64,
    drops: u64,
    resumes: u64,
    joins: u64,
    resyncs: [u64; 7],
    lost_changes: u64,
    injected: u64,
    failures: u64,
    checks: u64,
    max_graph: usize,
    restarts: u64,
    hostile_seeds: u64,
    never_ack_window: u64,
    replacements: u64,
}

type EditFn = Box<dyn FnOnce(&mut Buffer, u64) -> (Vec<TextEdit>, Option<u64>)>;

const WORDS: &[&str] = &["a", "bc", "def", "ghij", " ", "\n", "klmno ", "é", "日本", "pq\nrs"];

fn random_edit(rng: &mut Rng, readonly: bool) -> EditFn {
    let k = rng.below(10);
    let word: String = if readonly { "R".repeat(1 + rng.below(3) as usize) } else { WORDS[rng.below(WORDS.len() as u64) as usize].to_string() };
    let n = 1 + rng.below(6);
    let big = rng.chance(30);
    let paste_len = if big { 2000 + rng.below(4000) } else { 20 + rng.below(400) } as usize;
    let at = rng.next();
    match (k, readonly) {
        (_, true) | (0..=3, _) => Box::new(move |b, c| {
            let off = b.rope().char_to_byte(c as usize);
            (b.edit(&[(off..off, word.as_str())]), Some(c + word.chars().count() as u64))
        }),
        (4, _) => Box::new(move |b, c| {
            let r = b.rope();
            let end = (c + n).min(r.len_chars() as u64);
            let (s, e) = (r.char_to_byte(c as usize), r.char_to_byte(end as usize));
            (b.edit(&[(s..e, "")]), Some(c))
        }),
        (5, _) => Box::new(move |b, c| {
            let r = b.rope();
            let start = c.saturating_sub(n);
            let (s, e) = (r.char_to_byte(start as usize), r.char_to_byte(c as usize));
            (b.edit(&[(s..e, "")]), Some(start))
        }),
        (6, _) => Box::new(move |b, c| {
            let line = "pasted 0123456789 abcdefghijklmnopqrstuvwxyz é\n";
            let t: String = line.chars().cycle().take(paste_len).collect();
            let off = b.rope().char_to_byte(c as usize);
            let len = t.chars().count() as u64;
            (b.edit(&[(off..off, t)]), Some(c + len))
        }),
        (7, _) => Box::new(|b, _| (b.undo().map(|u| u.edits).unwrap_or_default(), None)),
        (8, _) => Box::new(|b, _| (b.redo().map(|u| u.edits).unwrap_or_default(), None)),
        _ => Box::new(move |b, c| {
            let r = b.rope();
            let len = r.len_chars() as u64;
            let s = if len == 0 { 0 } else { at % (len + 1) };
            let e = (s + n).min(len);
            let (bs, be) = (r.char_to_byte(s as usize), r.char_to_byte(e as usize));
            let _ = c;
            (b.edit(&[(bs..be, word.as_str())]), Some(s + word.chars().count() as u64))
        }),
    }
}

fn run(seed: u64, t: &mut Totals) -> Result<(), String> {
    let mut rng = Rng(seed ^ 0x5151_7777);
    let c = cfg(&mut rng);
    let base: String = (0..rng.below(200)).map(|_| WORDS[rng.below(WORDS.len() as u64) as usize]).collect::<String>().replace('R', "r");
    let mut limits = Limits { window_runs: 64, restart_runs: 400, ..Limits::default() };
    if c.split {
        limits.max_op_text = 1500;
        limits.max_ops_msg = 4000;
    }
    let mut w = World::new(&base, &c.readonly, limits.clone(), seed);
    w.hostile = c.hostile && std::env::var("FERRUM_SIM_NOHOSTILE").is_err();
    w.max_delay = c.max_delay;
    w.forbidden = Some('R');
    let n = c.readonly.len() as GuestId;
    let open_at: Vec<u64> = (0..n).map(|_| if rng.chance(500) { 0 } else { rng.below(c.steps / 2) }).collect();
    let mut reconnect_at: Vec<Option<u64>> = vec![None; n as usize];
    let mut reopen_at: Vec<Option<u64>> = vec![None; n as usize];
    if let Some(g) = c.never_ack {
        w.guests[g as usize - 1].never_ack = true;
    }
    for step in 0..c.steps {
        w.now += 1;
        for g in 1..=n {
            let i = g as usize - 1;
            // A disconnected guest opens nothing: it tries again a step later.
            if open_at[i] == step && w.guests[i].doc.is_none() {
                if w.guests[i].connected {
                    w.open(g);
                } else {
                    reopen_at[i] = Some(step + 1);
                }
            }
            if reconnect_at[i] == Some(step) {
                reconnect_at[i] = None;
                w.reconnect(g);
            }
            if reopen_at[i] == Some(step) {
                reopen_at[i] = None;
                if w.guests[i].doc.is_none() {
                    if w.guests[i].connected {
                        w.open(g);
                    } else {
                        reopen_at[i] = Some(step + 1);
                    }
                }
            }
        }
        // One local event, maybe.
        let r = rng.below(1000);
        match r {
            0..=449 => {
                let who = rng.below(n as u64 + 1) as GuestId;
                if who == 0 {
                    let f = random_edit(&mut rng, false);
                    w.host_edit(f);
                } else {
                    let i = who as usize - 1;
                    let ro = c.readonly[i];
                    if !w.guests[i].never_ack && (!ro || rng.chance(300)) {
                        let f = random_edit(&mut rng, ro);
                        w.guest_edit(who, f);
                    }
                }
            }
            450..=549 => {
                let who = rng.below(n as u64 + 1) as GuestId;
                let pos = rng.next() % 1000;
                if who == 0 {
                    w.host_move(pos);
                } else {
                    w.guest_move(who, pos);
                }
            }
            550..=569 => w.host_save(),
            570..=581 if c.faults => {
                let g = 1 + rng.below(n as u64) as GuestId;
                let i = g as usize - 1;
                if w.guests[i].connected && reconnect_at[i].is_none() {
                    // Sometimes with an edit typed in the very turn of the drop (in the
                    // buffer, not taken yet).
                    if rng.chance(500)
                        && !c.readonly[i]
                        && let Some(b) = w.guests[i].doc.as_mut().filter(|d| d.is_live()).and_then(|d| d.buffer_mut())
                    {
                        let at = b.rope().char_to_byte(b.rope().len_chars() / 2);
                        b.edit(&[(at..at, "~drop~")]);
                    }
                    w.disconnect(g);
                    reconnect_at[i] = Some(step + 1 + rng.below(40));
                }
            }
            582..=584 if c.faults => w.replace_host_buffer(),
            585..=590 if c.faults => w.corrupt_next_check = true,
            591..=596 if c.faults => {
                let g = 1 + rng.below(n as u64) as GuestId;
                let i = g as usize - 1;
                if w.guests[i].connected && w.guests[i].doc.is_some() {
                    w.close(g);
                    reopen_at[i] = Some(step + 1 + rng.below(30));
                }
            }
            _ => {}
        }
        // Every link delivers what is due, in a random order of guests.
        let mut order: Vec<GuestId> = (1..=n).collect();
        for k in (1..order.len()).rev() {
            order.swap(k, rng.below(k as u64 + 1) as usize);
        }
        for g in order {
            let up = rng.chance(500);
            w.deliver(g, up, usize::MAX);
            w.deliver(g, !up, usize::MAX);
        }
    }
    // Quiescence: faults off, everyone back, acknowledging and in the document.
    w.hostile = false;
    w.corrupt_next_check = false;
    for g in 1..=n {
        let i = g as usize - 1;
        w.guests[i].never_ack = false;
        w.reconnect(g);
        if w.guests[i].doc.is_none() {
            w.open(g);
        }
    }
    w.settle()?;
    if let Err(e) = w.check_converged() {
        dump(&w);
        return Err(e);
    }
    // One more keystroke on top of everything: a critical version every floor reaches.
    w.host_edit(Box::new(|b: &mut Buffer, c: u64| {
        let off = b.rope().char_to_byte(c as usize);
        (b.edit(&[(off..off, "!")]), Some(c + 1))
    }));
    w.settle()?;
    w.check_converged()?;
    let st = w.host.buf.collab_stats();
    if st.graph_runs != 0 {
        return Err(format!("the host's graph is not empty at quiescence: {st:?}"));
    }
    for gu in &mut w.guests {
        let d = gu.doc.as_mut().unwrap();
        let gs = d.buffer().unwrap().collab_stats();
        if gs.graph_runs != 0 {
            return Err(format!("guest {}'s graph is not empty at quiescence: {gs:?}", gu.id));
        }
        if !d.dirty() {
            return Err(format!("guest {} is clean, the host is dirty", gu.id));
        }
    }
    if !c.hostile {
        w.check_presence()?;
    }
    w.host_save();
    w.settle()?;
    for gu in &mut w.guests {
        if gu.doc.as_mut().unwrap().dirty() {
            return Err(format!("guest {} is dirty after the host saved", gu.id));
        }
    }
    // Faults the run injected are the only convergence failures.
    if w.stats.convergence_failures > w.stats.injected_corruptions {
        return Err(format!("{} convergence failures, {} injected", w.stats.convergence_failures, w.stats.injected_corruptions));
    }
    // Bounds.
    let hs = w.host.doc.stats().clone();
    if hs.max_ops_msg > limits.max_ops_msg || hs.max_op_text > limits.max_op_text || hs.max_relay_msg > limits.max_ops_msg {
        return Err(format!("a message bound was exceeded: {hs:?}"));
    }
    if w.stats.max_presence_sels > 64 {
        return Err("more than 64 selections travelled".into());
    }
    // Only a guest that never acknowledges (or was away, or saw a hostile network) is
    // resynchronised by the window bound.
    if !c.hostile {
        for gu in &w.guests {
            if Some(gu.id) != c.never_ack && !gu.disconnected_ever && w.resyncs(gu.id, ResyncReason::Window) > 0 && hs.restarts == 0 {
                return Err(format!("guest {} was resynced by the window bound: {:?}", gu.id, w.stats.resyncs));
            }
        }
    }
    // `FERRUM_SIM_REPORT_MERGE`: name the seeds where the merge engine refused a guest's
    // ops (expected only on runs with op splitting).


    if std::env::var("FERRUM_SIM_REPORT_MERGE").is_ok() && w.stats.resyncs.keys().any(|(_, r)| *r == ResyncReason::MergeError as u8) {
        eprintln!("merge resync: seed {seed} {c:?}");
    }
    t.seeds += 1;
    t.replicas += n as u64 + 1;
    t.local_edits += w.stats.local_edits;
    t.sent += w.net.sent;
    t.lost += w.net.lost;
    t.duplicated += w.net.duplicated;
    t.reordered += w.net.reordered;
    t.drops += w.net.drops;
    t.resumes += w.stats.resumes;
    t.joins += w.stats.joins;
    for ((_, r), k) in &w.stats.resyncs {
        t.resyncs[*r as usize] += k;
    }
    t.lost_changes += w.stats.lost_changes;
    t.injected += w.stats.injected_corruptions;
    t.failures += w.stats.convergence_failures;
    t.checks += w.guests.iter().map(|g| g.doc.as_ref().unwrap().stats().checks_compared).sum::<u64>();
    t.max_graph = t.max_graph.max(w.stats.max_graph_runs);
    t.restarts += hs.restarts;
    t.hostile_seeds += c.hostile as u64;
    t.replacements += w.stats.replacements;
    if let Some(g) = c.never_ack {
        t.never_ack_window += w.resyncs(g, ResyncReason::Window);
    }
    Ok(())
}

/// The state of every participant, when a run fails.
fn dump(w: &World) {
    for gu in &w.guests {
        if let Some(d) = gu.doc.as_ref() {
            eprintln!(
                "guest {} phase {:?} gen {} upto {} stats {:?} sub {:?} graph {:?}",
                gu.id,
                d.phase(),
                d.generation(),
                d.upto(),
                d.stats(),
                w.host.doc.sub_info(gu.id),
                d.buffer().map(|b| b.collab_stats())
            );
        }
    }
    eprintln!("host {:?} {:?} {:?}", w.host.doc.stats(), w.host.buf.collab_stats(), w.stats);
}

fn env(var: &str, default: u64) -> u64 {
    std::env::var(var).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

fn sim(seeds: u64, first: u64) {
    let mut t = Totals::default();
    if let Ok(s) = std::env::var("FERRUM_SIM_SEED") {
        let seed: u64 = s.parse().unwrap();
        let mut rng = Rng(seed ^ 0x5151_7777);
        eprintln!("seed {seed}: {:?}", cfg(&mut rng));
        run(seed, &mut t).unwrap_or_else(|e| panic!("seed {seed}: {e}"));
        return;
    }
    for seed in first..first + seeds {
        let res = catch_unwind(AssertUnwindSafe(|| run(seed, &mut t)));
        let err = match res {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => e,
            Err(p) => p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default(),
        };
        let mut rng = Rng(seed ^ 0x5151_7777);
        panic!("seed {seed} failed ({:?}): {err}\nrerun with FERRUM_SIM_SEED={seed}", cfg(&mut rng));
    }
    let lossrate = t.lost as f64 / t.sent.max(1) as f64 * 100.0;
    eprintln!(
        "sim: {} seeds, {} replicas (host + guests), {} local edits; {} messages sent, {} lost in {} connection drops ({lossrate:.2} %), {} duplicated and {} reordered on {} hostile runs; {} resumes, {} joins, {} host buffer replacements; resyncs by reason [merge, window, requested, replaced, read-only, rejoin] = {:?}; {} local changes reported lost; {} convergence checks compared, {} failures for {} injected corruptions; largest graph {} runs, {} graph restarts; window resyncs of never-acknowledging guests {}",
        t.seeds,
        t.replicas,
        t.local_edits,
        t.sent,
        t.lost,
        t.drops,
        t.duplicated,
        t.reordered,
        t.hostile_seeds,
        t.resumes,
        t.joins,
        t.replacements,
        &t.resyncs[1..],
        t.lost_changes,
        t.checks,
        t.failures,
        t.injected,
        t.max_graph,
        t.restarts,
        t.never_ack_window,
    );
    assert!(t.never_ack_window > 0 || seeds < 200, "the window bound never resynced a never-acknowledging guest");
}

#[test]
fn simulated_sessions_converge() {
    sim(env("FERRUM_SIM_SEEDS", 5_000), env("FERRUM_SIM_FIRST", 0));
}

#[test]
#[ignore = "soak: FERRUM_SIM_SEEDS=100000 cargo test -p ferrum-collab --test sim --release -- --ignored"]
fn simulated_sessions_soak() {
    sim(env("FERRUM_SIM_SEEDS", 100_000), env("FERRUM_SIM_FIRST", 1_000_000));
}
