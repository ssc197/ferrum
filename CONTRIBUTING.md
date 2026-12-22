# Contributing to Ferrum

Thanks for your interest. Ferrum is alpha, so things move fast and every report helps.

## Report a bug or ask for a feature

Open an issue: <https://github.com/ssc197/ferrum/issues/new/choose>. Pick **Bug report** or **Feature
request**; each asks a few short questions.

- Never paste API keys, tokens or other secrets into an issue.
- A security problem goes through **Report a vulnerability** on the Security tab, not a public issue
  (see [SECURITY.md](SECURITY.md)).

## Send a change

1. Build Ferrum for your system: see [Build from source](README.md#build-from-source).
2. Make your change on a branch.
3. Run the tests that cover what you touched: `scripts/test-changed.sh`. Running every test takes hours; the
   script picks the ones that matter for your change.
4. Run `cargo clippy` on the crates you changed and fix what it reports.
5. If you added a dependency or changed what happens at start-up or on screen, run
   `python3 -I scripts/size-limits.py` (Linux). It fails when the release program, its idle memory, its start-up
   time or a full redraw has grown past the limits in `scripts/size-limits.txt`; raise a limit there only on
   purpose, in the same change. CI runs it too, without enforcing the times.
6. Open a pull request that says what changed and why. Small pull requests are reviewed sooner.

For a larger change, open an issue first so we can agree on the approach before you spend time on it.

## Licence

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by
you, as defined in the Apache-2.0 license, is dual licensed under MIT or Apache-2.0, without any additional
terms or conditions.
