//! Measurement harness for "context handoff instead of compaction".
//!
//! THIS IS A MODEL, NOT A MEASUREMENT OF REAL AGENTS. It uses the same deterministic token
//! model as the fake agents (`fake_claude` `"usage": {base, per_turn, window}`, `fake-codex`
//! `"usage_model"`): every turn sends the whole context as input and the context grows by
//! `per_turn`; the agents' own auto-compaction is modelled as one summarising turn whose
//! input is the whole context and which leaves `base + summary`; a handoff at 70 % costs
//! one notes turn (input: the whole context) and starts a new session with `base + doc`.
//! Prompt caching (cheaper re-sent input) and the quality of what each side keeps are NOT
//! modelled. Run: `cargo test -p ferrum-agent --test handoff_model -- --ignored --nocapture`.

use ferrum_agent::handoff::{Cost, Model, simulate};

fn row(name: &str, m: &Model, start: u64, turns: u32) -> (Cost, Cost) {
    let a = simulate(m, start, turns, None);
    let b = simulate(m, start, turns, Some(70));
    let saved = 100.0 * (a.input as f64 - b.input as f64) / a.input as f64;
    println!(
        "{name:<34} N={turns:>3}  (a) compaction: {:>10} input tokens, {} compactions | (b) handoff at 70%: {:>10} input tokens, {} handoffs+compactions | (b) uses {saved:.1}% fewer input tokens",
        a.input, a.resets, b.input, b.resets
    );
    (a, b)
}

#[test]
#[ignore]
fn handoff_versus_compaction_token_model() {
    println!("MODEL ONLY (not measured on real agents). Window 200k; session starts at 65% (130k).");
    let base = Model { window: 200_000, base: 15_000, per_turn: 8_000, summary: 20_000, compact_at: 100, doc: 3_000, notes_out: 400 };
    for turns in [10, 20, 40, 80] {
        row("per turn 8k, summary 20k, doc 3k", &base, 130_000, turns);
    }
    for (name, m) in [
        ("per turn 4k", Model { per_turn: 4_000, ..base }),
        ("per turn 16k", Model { per_turn: 16_000, ..base }),
        ("summary 40k (richer compaction)", Model { summary: 40_000, ..base }),
        ("doc 8k (long handoff)", Model { doc: 8_000, ..base }),
        ("compaction at 92% (earlier)", Model { compact_at: 92, ..base }),
    ] {
        row(name, &m, 130_000, 40);
    }
}

/// The model's invariants (always run): no reset before the threshold; the handoff resets
/// at 70 %; the compaction never lets the context pass the window.
#[test]
fn the_token_model_behaves() {
    let m = Model { window: 200_000, base: 15_000, per_turn: 8_000, summary: 20_000, compact_at: 100, doc: 3_000, notes_out: 400 };
    assert_eq!(simulate(&m, 20_000, 5, Some(70)).resets, 0);
    let b = simulate(&m, 140_000, 1, Some(70));
    assert_eq!((b.resets, b.input), (1, 140_000 + 18_000));
    for n in 1..100 {
        assert!(simulate(&m, 20_000, n, None).context <= m.window);
    }
}
