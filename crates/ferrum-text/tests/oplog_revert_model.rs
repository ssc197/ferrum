//! Selective revert against an independent tombstone model (written by the second
//! review; complements `oplog_model.rs` with plain-checkpoint restores (Rollback ops),
//! atomic hold + restore (dropped ops) and refusal classification).
//!
//! The model is a list of char instances. Every engine action (multi-range edits,
//! multi-cursor typing bursts, backspace bursts, undo, redo, revert, plain-checkpoint
//! restore = Rollback ops, atomic hold + restore = dropped ops) is recorded as UNIT ops
//! in real time order with the visible position it had, its group and the unit it inverts
//! or repeats. For a revert of group G the model replays every unit from the base on a
//! fresh tombstone list and classifies each later unit outside G's closure:
//! - Invalid: deletes a char G's closure inserted (no meaning without G: must refuse);
//! - Ambiguous: inserts into a gap holding a G-deleted char (would be visible without G)
//!   with no G-inserted neighbour: its side of that char is unknown (refusal justified);
//! - Policy: the same, but exactly one neighbour is G-inserted text (a replacement): the
//!   documented rule puts the insert on the outer side, the model does the same;
//! - Inside: inserts between two G-inserted chars (a conservative refusal).
//!
//! The expected result is the document had G's closure never happened. Checked:
//! engine success => text AND per-char attribution equal the model; engine refusal with
//! no Invalid / Ambiguous / Inside flag => unjustified refusal (counted and printed).
//!
//! FERRUM_PROPTEST_SEEDS (default 200) x FERRUM_MODEL_STEPS (default 120).

use ferrum_text::oplog::*;
use ferrum_text::*;
use std::collections::HashMap;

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
    fn letter(&mut self) -> char {
        (b'a' + self.below(26) as u8) as char
    }
}

fn env(name: &str, d: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attr {
    Base,
    Op(Author, GroupId),
}

#[derive(Clone, Debug)]
struct Unit {
    ins: bool,
    pos: usize,
    ch: char,
    group: GroupId,
    /// The unit this one inverts (undo / revert / rollback) or repeats (redo).
    origin: Option<usize>,
    /// Attribution of the char this unit inserts.
    attr: Attr,
}

#[derive(Clone, Copy, Debug)]
struct Live {
    ch: char,
    attr: Attr,
    /// Unit that created this instance (None: base); kept for debugging output.
    #[allow(dead_code)]
    by: Option<usize>,
}

#[derive(Clone, Default)]
struct Model {
    base: Vec<char>,
    units: Vec<Unit>,
    live: Vec<Live>,
    /// Undo stack of actions (each a list of unit indices in application order) and redo.
    undo: Vec<Vec<usize>>,
    redo: Vec<Vec<usize>>,
}

#[derive(Default, Debug, Clone, Copy)]
struct Flags {
    invalid: usize,
    ambiguous: usize,
    policy: usize,
    inside: usize,
    /// Ambiguous units: (unit index, gap length).
    amb: [Option<(usize, usize)>; 4],
}

impl Model {
    fn text(&self) -> String {
        self.live.iter().map(|c| c.ch).collect()
    }

    /// Apply one unit to the live doc; returns its index.
    fn push(&mut self, mut u: Unit) -> usize {
        let i = self.units.len();
        if u.ins {
            // Restoring inserts take the attribution the restored / repeated char had.
            if let Some(o) = u.origin {
                u.attr = self.units[o].attr_of_target(&self.units);
            }
            self.live.insert(u.pos, Live { ch: u.ch, attr: u.attr, by: Some(i) });
        } else {
            let c = self.live.remove(u.pos);
            assert_eq!(c.ch, u.ch, "model: deleting the wrong char");
            u.attr = c.attr; // what this delete removed
        }
        self.units.push(u);
        i
    }

    /// Inverse unit of unit `i` given the live doc is exactly the state right after it.
    fn inverse(&self, i: usize, group: GroupId) -> Unit {
        let u = &self.units[i];
        Unit { ins: !u.ins, pos: u.pos, ch: u.ch, group, origin: Some(i), attr: u.attr }
    }

    fn apply_action(&mut self, us: Vec<Unit>) -> Vec<usize> {
        us.into_iter().map(|u| self.push(u)).collect()
    }

    fn undo(&mut self, group: GroupId) -> bool {
        let Some(a) = self.undo.pop() else { return false };
        let inv: Vec<Unit> = a.iter().rev().map(|&i| self.inverse(i, group)).collect();
        // positions: the inverse of the k-th last unit applies to the state after it
        for u in inv {
            self.push(u);
        }
        self.redo.push(a);
        true
    }

    fn redo(&mut self, group: GroupId) -> bool {
        let Some(a) = self.redo.pop() else { return false };
        for &i in &a {
            let u = self.units[i].clone();
            self.push(Unit { ins: u.ins, pos: u.pos, ch: u.ch, group, origin: Some(i), attr: u.attr });
        }
        self.undo.push(a);
        true
    }

    fn closure(&self, g: GroupId) -> Vec<bool> {
        let mut c = vec![false; self.units.len()];
        for (i, u) in self.units.iter().enumerate() {
            c[i] = u.group == g || u.origin.is_some_and(|o| c[o]);
        }
        c
    }

    /// The document had G's closure never happened, the flags, and the revert's units.
    fn revert_plan(&self, g: GroupId, rg: GroupId) -> (Vec<(char, Attr)>, Flags, Vec<Unit>) {
        self.revert_plan_with(g, rg, None)
    }

    /// Whether some placement of an ambiguous unit inside its gap changes the result text
    /// (a genuine ambiguity), or every placement gives the same text.
    fn genuinely_ambiguous(&self, g: GroupId, f: &Flags) -> bool {
        let (base, _, _) = self.revert_plan(g, g);
        let base: String = base.iter().map(|x| x.0).collect();
        for &(u, n) in f.amb.iter().flatten() {
            for slot in 0..=n {
                let (w, _, _) = self.revert_plan_with(g, g, Some((u, slot)));
                if w.iter().map(|x| x.0).collect::<String>() != base {
                    return true;
                }
            }
        }
        false
    }

    fn revert_plan_with(&self, g: GroupId, rg: GroupId, place: Option<(usize, usize)>) -> (Vec<(char, Attr)>, Flags, Vec<Unit>) {
        #[derive(Clone, Copy)]
        struct T {
            ch: char,
            attr: Attr,
            ins_by: Option<usize>,
            del_by: Option<usize>,
        }
        let cl = self.closure(g);
        let mut list: Vec<T> = self.base.iter().map(|&ch| T { ch, attr: Attr::Base, ins_by: None, del_by: None }).collect();
        let mut f = Flags::default();
        let in_cl = |x: Option<usize>| x.is_some_and(|i| cl[i]);
        for (i, u) in self.units.iter().enumerate() {
            let vis: Vec<usize> = (0..list.len()).filter(|&k| list[k].del_by.is_none()).collect();
            if u.ins {
                let left = u.pos.checked_sub(1).map(|p| vis[p]);
                let right = vis.get(u.pos).copied();
                let gs = left.map_or(0, |l| l + 1);
                let ge = right.unwrap_or(list.len());
                let mut at = ge;
                if !cl[i] {
                    let relevant = (gs..ge).any(|k| in_cl(list[k].del_by) && !in_cl(list[k].ins_by));
                    let lci = left.is_some_and(|l| in_cl(list[l].ins_by));
                    let rci = right.is_some_and(|r| in_cl(list[r].ins_by));
                    if lci && rci {
                        f.inside += 1;
                    }
                    if relevant {
                        if lci != rci {
                            f.policy += 1;
                            if rci {
                                at = gs;
                            }
                        } else {
                            if f.ambiguous < 4 {
                                f.amb[f.ambiguous] = Some((i, ge - gs));
                            }
                            f.ambiguous += 1;
                        }
                    }
                }
                if let Some((pu, slot)) = place
                    && pu == i
                {
                    at = gs + slot;
                }
                list.insert(at, T { ch: u.ch, attr: u.attr_ins(), ins_by: Some(i), del_by: None });
            } else {
                let k = vis[u.pos];
                assert_eq!(list[k].ch, u.ch);
                if !cl[i] && in_cl(list[k].ins_by) {
                    f.invalid += 1;
                }
                list[k].del_by = Some(i);
            }
        }
        // Without the closure: chars not inserted by it, alive or deleted only by it.
        let keep = |t: &T| !in_cl(t.ins_by) && t.del_by.is_none_or(|d| cl[d]);
        let want: Vec<(char, Attr)> = list.iter().filter(|t| keep(t)).map(|t| (t.ch, t.attr)).collect();
        // The revert's units, document order.
        let mut out = Vec::new();
        let mut cur = 0usize;
        for t in &list {
            let visible = t.del_by.is_none();
            if visible && !keep(t) {
                out.push(Unit { ins: false, pos: cur, ch: t.ch, group: rg, origin: t.ins_by, attr: t.attr });
            } else if visible {
                cur += 1;
            } else if keep(t) {
                out.push(Unit { ins: true, pos: cur, ch: t.ch, group: rg, origin: t.del_by, attr: t.attr });
                cur += 1;
            }
        }
        (want, f, out)
    }
}

impl Unit {
    fn attr_ins(&self) -> Attr {
        self.attr
    }
    /// For a unit used as an origin: the attribution of the char it concerns.
    fn attr_of_target(&self, _units: &[Unit]) -> Attr {
        self.attr
    }
}

fn engine_attrs(b: &Buffer) -> Vec<Attr> {
    let t = b.text();
    t.char_indices()
        .map(|(o, _)| match b.attribution_at(o) {
            Some(AttrSource::Op { author, group, .. }) => Attr::Op(author, group),
            _ => Attr::Base,
        })
        .collect()
}

#[derive(Default, Debug)]
struct Stats {
    reverts: usize,
    ok: usize,
    refused: usize,
    refused_justified: usize,
    refused_inside_only: usize,
    refused_unjustified: usize,
    refused_policy_only: usize,
    evicted: usize,
    ok_with_policy: usize,
    false_success: usize,
    ok_spurious_ambiguity: usize,
}

fn ctx_for(rng: &mut Rng, fixed: &[GroupId]) -> (Author, GroupId) {
    match rng.below(5) {
        0 => (Author::Agent(AgentId(1)), fixed[0]),
        1 => (Author::Agent(AgentId(2)), fixed[1]),
        2 => (Author::Tool(ToolKind::LspFormat), GroupId::fresh()),
        _ => (Author::Human, GroupId::fresh()),
    }
}

/// One seed. Returns Err(description) on a model/engine disagreement.
fn run(seed: u64, steps: usize, stats: &mut Stats) -> Result<(), String> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let base: String = (0..rng.below(20)).map(|_| rng.letter()).collect();
    let mut b = Buffer::from_str(&base);
    b.set_undo_merge_timeout(std::time::Duration::from_secs(3600));
    if rng.below(4) == 0 {
        b.set_undo_budget(64 + rng.below(400));
    }
    if seed % 2 == 1 {
        // Compact the op log every few runs, keeping almost no unreferenced history.
        b.set_compaction(8, Some(4));
    }
    let mut m = Model { base: base.chars().collect(), live: base.chars().map(|ch| Live { ch, attr: Attr::Base, by: None }).collect(), ..Default::default() };
    let fixed = [GroupId::fresh(), GroupId::fresh()];
    let mut groups: Vec<GroupId> = fixed.to_vec();
    let cfg = commands::EditConfig::default();
    let mut log = Vec::<String>::new();
    for step in 0..steps {
        let len = m.live.len();
        let choice = rng.below(100);
        b.break_undo_group();
        let (author, g) = ctx_for(&mut rng, &fixed);
        let ctx = EditContext::new(author, g);
        if !groups.contains(&g) {
            groups.push(g);
        }
        let attr = Attr::Op(author, g);
        if choice < 30 {
            // multi-range edit: 1..3 disjoint ranges, applied last to first, each delete then insert
            let mut cuts: Vec<usize> = (0..2 * (1 + rng.below(3))).map(|_| rng.below(len + 1)).collect();
            cuts.sort();
            let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
            for w in cuts.chunks(2) {
                if edits.last().is_some_and(|(r, _): &(std::ops::Range<usize>, String)| r.end > w[0]) {
                    continue;
                }
                let t: String = (0..rng.below(4)).map(|_| rng.letter()).collect();
                edits.push((w[0]..w[1], t));
            }
            let mut us = Vec::new();
            // the model: last to first, in original coordinates (lower ones unaffected)
            let mut cur: Vec<char> = m.live.iter().map(|c| c.ch).collect();
            for (r, t) in edits.iter().rev() {
                for k in r.clone() {
                    let _ = k;
                    let ch = cur.remove(r.start);
                    us.push(Unit { ins: false, pos: r.start, ch, group: g, origin: None, attr });
                }
                for (k, ch) in t.chars().enumerate() {
                    cur.insert(r.start + k, ch);
                    us.push(Unit { ins: true, pos: r.start + k, ch, group: g, origin: None, attr });
                }
            }
            if us.is_empty() {
                continue;
            }
            b.with_context(ctx, |b| b.edit(&edits));
            let a = m.apply_action(us);
            m.undo.push(a);
            m.redo.clear();
            log.push(format!("{step}: edit {author} {edits:?}"));
        } else if choice < 45 {
            // multi-cursor typing burst (cursors >= 2 apart)
            let n = 1 + rng.below(3);
            let mut cs: Vec<usize> = (0..n).map(|_| rng.below(len + 1)).collect();
            cs.sort();
            cs.dedup();
            let keys = 1 + rng.below(6);
            let mut sels = SelectionSet::from_vec(cs.iter().map(|&c| Selection::cursor(c)).collect(), 0);
            let mut us = Vec::new();
            let mut cur = cs.clone();
            let mut doc: Vec<char> = m.live.iter().map(|c| c.ch).collect();
            let text: String = (0..keys).map(|_| rng.letter()).collect();
            for ch in text.chars() {
                for k in (0..cur.len()).rev() {
                    doc.insert(cur[k], ch);
                    us.push(Unit { ins: true, pos: cur[k], ch, group: g, origin: None, attr });
                }
                for (k, c) in cur.iter_mut().enumerate() {
                    *c += k + 1;
                }
            }
            let n0 = b.current_undo_node();
            b.with_context(ctx, |b| {
                for ch in text.chars() {
                    commands::insert_text(b, &mut sels, &ch.to_string(), &cfg);
                }
            });
            let cur = b.current_undo_node();
            if !(b.undo_parent(cur) == Some(n0) || !b.undo_nodes().contains(&n0)) {
                return Err(format!("seed {seed} step {step}: burst was not exactly one undo step"));
            }
            let a = m.apply_action(us);
            m.undo.push(a);
            m.redo.clear();
            log.push(format!("{step}: type {author} cursors {cs:?} {text:?}"));
        } else if choice < 52 && len > 0 {
            // backspace burst, one cursor
            let c = 1 + rng.below(len);
            let n = 1 + rng.below(c.min(4));
            let mut sels = SelectionSet::cursor(c);
            let mut us = Vec::new();
            for k in 0..n {
                let p = c - k - 1;
                us.push(Unit { ins: false, pos: p, ch: m.live[p].ch, group: g, origin: None, attr });
            }
            let n0 = b.current_undo_node();
            b.with_context(ctx, |b| {
                for _ in 0..n {
                    commands::backspace(b, &mut sels, &cfg);
                }
            });
            let cur = b.current_undo_node();
            if !(b.undo_parent(cur) == Some(n0) || !b.undo_nodes().contains(&n0)) {
                return Err(format!("seed {seed} step {step}: backspace burst was not exactly one undo step"));
            }
            let a = m.apply_action(us);
            m.undo.push(a);
            m.redo.clear();
            log.push(format!("{step}: backspace {author} at {c} x{n}"));
        } else if choice < 64 {
            let did = b.with_context(ctx, |b| b.undo().is_some());
            let mdid = m.undo(g);
            if did != mdid {
                return Err(format!("seed {seed} step {step}: undo availability engine {did} model {mdid}"));
            }
            log.push(format!("{step}: undo {author}"));
        } else if choice < 72 {
            let did = b.with_context(ctx, |b| b.redo().is_some());
            let mdid = m.redo(g);
            if did != mdid {
                return Err(format!("seed {seed} step {step}: redo availability engine {did} model {mdid}"));
            }
            log.push(format!("{step}: redo {author}"));
        } else if choice < 92 {
            // revert a group (bias to recent ones: reverts of reverts)
            let target = if rng.below(2) == 0 { groups[groups.len() - 1 - rng.below(groups.len().min(4))] } else { groups[rng.below(groups.len())] };
            if !b.has_group(target) {
                continue;
            }
            stats.reverts += 1;
            let (want, f, us) = m.revert_plan(target, g);
            let before = (b.text(), engine_attrs(&b));
            let r = b.with_context(ctx, |b| b.revert_group(target));
            match r {
                Ok(_) => {
                    stats.ok += 1;
                    if f.policy > 0 {
                        stats.ok_with_policy += 1;
                    }
                    let got: Vec<(char, Attr)> = b.text().chars().zip(engine_attrs(&b)).collect();
                    let amb = f.ambiguous > 0 && m.genuinely_ambiguous(target, &f);
                    if f.ambiguous > 0 && !amb {
                        stats.ok_spurious_ambiguity += 1;
                        if stats.ok_spurious_ambiguity == 1 && std::env::var("OPLOG_REVERT_DEBUG").is_ok() {
                            let amb_units: Vec<String> = f.amb.iter().flatten().map(|&(u, n)| format!("unit {u} {:?} gap {n}", m.units[u])).collect();
                            println!(
                                "SPURIOUS seed {seed} step {step} target {target:?} before {:?} after {:?}\n amb {amb_units:?}\n history:\n{}",
                                before.0,
                                b.text(),
                                log.join("\n")
                            );
                        }
                    }
                    if f.invalid > 0 || amb || got != want {
                        stats.false_success += 1;
                        return Err(format!(
                            "seed {seed} step {step}: FALSE SUCCESS reverting {target:?} flags {f:?}\n before {:?}\n engine {:?}\n model  {:?}\n history:\n{}",
                            before.0,
                            b.text(),
                            want.iter().map(|x| x.0).collect::<String>(),
                            log.join("\n")
                        ));
                    }
                    if !us.is_empty() {
                        let a = m.apply_action(us);
                        m.undo.push(a);
                        m.redo.clear();
                    }
                    log.push(format!("{step}: revert {target:?} -> ok (flags {f:?})"));
                }
                Err(RevertError::Conflicts(_)) => {
                    stats.refused += 1;
                    if (b.text(), engine_attrs(&b)) != before {
                        return Err(format!("seed {seed} step {step}: a refused revert changed the document"));
                    }
                    if f.invalid > 0 || f.ambiguous > 0 {
                        stats.refused_justified += 1;
                    } else if f.inside > 0 {
                        stats.refused_inside_only += 1;
                    } else if f.policy > 0 {
                        stats.refused_policy_only += 1;
                    } else {
                        stats.refused_unjustified += 1;
                        if stats.refused_unjustified <= 3 {
                            println!(
                                "UNJUSTIFIED refusal seed {seed} step {step} reverting {target:?}: model expects {:?}\n history:\n{}",
                                want.iter().map(|x| x.0).collect::<String>(),
                                log.join("\n")
                            );
                        }
                    }
                    log.push(format!("{step}: revert {target:?} -> conflict (flags {f:?})"));
                }
                Err(RevertError::Evicted) => {
                    stats.evicted += 1;
                }
                Err(e) => return Err(format!("seed {seed} step {step}: {e:?}")),
            }
        } else if choice < 96 {
            // plain checkpoint, 1-2 actions, restore: Rollback ops of everything since
            let cp = b.checkpoint();
            let snap = (m.undo.clone(), m.redo.clone());
            let mark = m.units.len();
            let k = 1 + rng.below(2);
            for _ in 0..k {
                let at = rng.below(m.live.len() + 1);
                let ch = rng.letter();
                b.break_undo_group();
                b.with_context(ctx, |b| b.edit(&[(at..at, ch.to_string())]));
                let a = m.apply_action(vec![Unit { ins: true, pos: at, ch, group: g, origin: None, attr }]);
                m.undo.push(a);
                m.redo.clear();
            }
            let rg = GroupId::fresh();
            groups.push(rg);
            match b.with_context(EditContext::new(Author::Human, rg), |b| b.restore(&cp)) {
                Ok(_) => {
                    let since: Vec<usize> = (mark..m.units.len()).collect();
                    for &i in since.iter().rev() {
                        let inv = m.inverse(i, rg);
                        m.push(inv);
                    }
                    m.undo = snap.0;
                    m.redo = snap.1;
                    log.push(format!("{step}: checkpoint + {k} inserts + restore (rollback group {rg:?})"));
                }
                Err(RestoreError::HistoryChanged) => log.push(format!("{step}: checkpoint restore refused (history evicted)")),
                Err(e) => return Err(format!("seed {seed} step {step}: restore {e:?}")),
            }
        } else {
            // atomic hold: an edit, then restore (dropped) or commit
            let cp = b.begin_atomic();
            let at = rng.below(len + 1);
            let ch = rng.letter();
            b.with_context(ctx, |b| b.edit(&[(at..at, ch.to_string())]));
            if rng.below(2) == 0 {
                b.restore(&cp).map_err(|e| format!("atomic restore {e:?}"))?;
                log.push(format!("{step}: atomic insert dropped"));
            } else {
                b.commit(&cp);
                let a = m.apply_action(vec![Unit { ins: true, pos: at, ch, group: g, origin: None, attr }]);
                m.undo.push(a);
                m.redo.clear();
                log.push(format!("{step}: atomic insert {ch:?} at {at} committed"));
            }
        }
        // The undo budget may have dropped the oldest steps / redo branches.
        while m.undo.len() > b.undo_depth() {
            m.undo.remove(0);
        }
        while m.redo.len() > b.redo_depth() {
            m.redo.remove(0);
        }
        let got: Vec<(char, Attr)> = b.text().chars().zip(engine_attrs(&b)).collect();
        let want: Vec<(char, Attr)> = m.live.iter().map(|c| (c.ch, c.attr)).collect();
        if got != want {
            return Err(format!(
                "seed {seed} step {step}: engine {:?} model {:?}\n attrs differ: {}\n history:\n{}",
                b.text(),
                m.text(),
                got.iter().map(|x| x.0).collect::<String>() == want.iter().map(|x| x.0).collect::<String>(),
                log.join("\n")
            ));
        }
    }
    b.debug_check().map_err(|e| format!("seed {seed}: debug_check {e}"))?;
    Ok(())
}

#[test]
fn revert_matches_independent_tombstone_model() {
    let seeds = env("FERRUM_PROPTEST_SEEDS", 200);
    let steps = env("FERRUM_MODEL_STEPS", 120) as usize;
    let mut stats = Stats::default();
    let mut failures = Vec::new();
    for s in 0..seeds {
        if let Err(e) = run(s, steps, &mut stats) {
            failures.push(e);
        }
    }
    println!("{stats:#?}");
    failures.sort_by_key(|f| !f.contains("FALSE"));
    for f in failures.iter().take(3) {
        println!("---\n{f}");
    }
    let _ = HashMap::<u8, u8>::new();
    assert!(failures.is_empty(), "{} of {seeds} seeds disagree", failures.len());
}
