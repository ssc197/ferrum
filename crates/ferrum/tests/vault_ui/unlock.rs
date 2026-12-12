use crate::vault_env::*;
use serde_json::Value;

#[test]
fn the_secret_prompt_shows_no_text_in_dump_state() {
    let e = env();
    let s = format!("cmd vault.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\ntext sk-canary-0123456789\n{}key enter\nwait 200\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!a.contains("canary"), "the whole dump holds no part of the value");
    let a: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(a["quickInput"]["len"], 20);
    assert_eq!(a["quickInput"]["text"], "");
    assert_eq!(state(&e, "b.json")["vault"]["testSecretLen"], 20, "the callback got the value");
}

#[test]
fn a_rejected_secret_keeps_the_prompt_and_escape_closes_it() {
    let e = env();
    let s = format!(
        "cmd vault.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\nkey c x z y shift+c\nkey enter\nwait 100\n{}key escape\nwait 100\n{}",
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["quickInput"]["mode"], "secret", "the prompt stays open");
    assert_eq!(a["quickInput"]["len"], 5, "real keypresses (KeyDown with text) are typed, c x z y and Shift+C too; the value is kept to be fixed");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("too short"), "the reason replaces the message: {msg}");
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null(), "Escape closes it");
    assert!(b["vault"]["testSecretLen"].is_null(), "nothing was accepted");
}

// --- the vault flows -------------------------------------------------------------

#[cfg(not(windows))]
use ferrum_vault::vault_file::{KeyKind, VaultFile};

/// The new passphrase of the change-passphrase tests (outside Windows).
const NEW: &str = "a different passphrase 2026";

/// Waits for the secret step `asking` (`set`, `repeat`, `unlock`, `old`).
fn asking(what: &str) -> String {
    format!("wait-for 5000 /vault/unlock/asking == \"{what}\"\nwait-for 5000 /quickInput/mode == \"secret\"\n")
}

/// The `/vault/unlock` part of the dump `name`.
#[cfg(not(windows))]
fn unlock_of(e: &Env, name: &str) -> Value {
    state(e, name)["vault"]["unlock"].clone()
}

/// The Set Passphrase dialog, answered with "Set Passphrase..." (a focus move past the
/// input guard, then Enter).
#[cfg(not(windows))]
const SET_DIALOG_OK: &str = "wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n";

#[cfg(not(windows))]
#[test]
fn first_time_setup_without_a_keyring() {
    let e = env();
    let s = format!(
        "{REFRESH}{}cmd vault.setPassphrase\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\n{}key enter\n{}text {PASS}\nkey enter\n{}text {PASS}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n{}",
        dump(&e, "a.json"),
        dump(&e, "m.json"),
        dump(&e, "t.json"),
        asking("set"),
        asking("repeat"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "none");
    assert_eq!(a["vault"]["file"]["setup"], "passphrase");
    assert_eq!(a["vault"]["unlock"]["banner"], serde_json::json!(["No system keyring was found. Protect the vault with a passphrase", "Set Passphrase..."]));
    assert_eq!(a["vault"]["unlock"]["asking"], Value::Null);
    assert_eq!(a["vault"]["unlock"]["testOk"], 0);
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], "Protect the vault with a passphrase?");
    let why = a["vault"]["file"]["reason"].as_str().expect("the reason there is no keyring");
    assert_eq!(
        m["detail"],
        format!("No system keyring was found ({why}). Ferrum asks for the passphrase once each time it runs. A lost passphrase cannot be recovered: the keys are gone and you start over.")
    );
    assert_eq!(m["buttons"], serde_json::json!(["Set Passphrase...", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(state(&e, "t.json")["modal"]["selected"], "Set Passphrase...");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "open");
    assert_eq!(b["vault"]["file"]["kind"], "passphrase");
    assert_eq!(b["vault"]["unlock"]["banner"], serde_json::json!([]));
    assert_eq!(b["vault"]["unlock"]["asking"], Value::Null);
    assert!(b["quickInput"].is_null());
    assert_eq!(VaultFile::probe(&vault_dir(&e)).unwrap(), Some(KeyKind::Passphrase));

    // the next run starts locked and the banner offers Unlock...
    let (code, out) = run(&e, &format!("{REFRESH}{}", dump(&e, "c.json")));
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["file"]["state"], "locked");
    assert_eq!(c["vault"]["unlock"]["banner"], serde_json::json!(["The vault is locked.", "Unlock..."]));
}

#[cfg(not(windows))]
#[test]
fn a_mismatch_starts_again_and_creates_nothing() {
    let e = env();
    let s = format!(
        "{REFRESH}cmd vault.setPassphrase\n{SET_DIALOG_OK}{}text {PASS}\nkey enter\n{}text {NEW}\nkey enter\n{}{}key escape\nwait 200\n{}",
        asking("set"),
        asking("repeat"),
        asking("set"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], serde_json::json!(["The passphrases do not match."]));
    assert_eq!(a["quickInput"]["message"], "New vault passphrase (at least 8 characters)", "the first prompt again");
    assert_eq!(a["quickInput"]["len"], 0);
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null());
    assert_eq!(b["vault"]["unlock"]["asking"], Value::Null);
    assert_eq!(b["vault"]["file"]["state"], "none");
    assert_eq!(b["notifications"], serde_json::json!(["The passphrases do not match."]), "a plain Set Passphrase cancelled says nothing more");
    assert!(!vault_dir(&e).join("vault.bin").exists(), "no vault was created");
}

#[cfg(not(windows))]
#[test]
fn a_short_passphrase_is_refused_in_the_prompt() {
    let e = env();
    let s = format!("{REFRESH}cmd vault.setPassphrase\n{SET_DIALOG_OK}{}text sevench\nkey enter\nwait 200\n{}", asking("set"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("at least 8 characters"), "{msg}");
    assert_ne!(msg, "New vault passphrase (at least 8 characters)", "the reason replaced the message");
    assert_eq!(a["quickInput"]["mode"], "secret", "the prompt stays");
    assert_eq!(a["quickInput"]["len"], 7);
    assert_eq!(a["vault"]["unlock"]["asking"], "set");
    assert!(!vault_dir(&e).join("vault.bin").exists());
}

#[cfg(not(windows))]
#[test]
fn unlock_wrong_then_right() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd vault.unlock\n{}{}text not the passphrase at all\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}text {PASS}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n{}",
        asking("unlock"),
        dump(&e, "p.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "p.json")["quickInput"]["message"], "Vault passphrase");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "locked");
    assert_eq!(a["vault"]["unlock"]["asking"], "unlock");
    assert_eq!(a["quickInput"]["len"], 0, "a fresh input");
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null());
    assert_eq!(b["vault"]["unlock"]["asking"], Value::Null);
    assert_eq!(b["vault"]["unlock"]["banner"], serde_json::json!([]));
    assert_eq!(b["notifications"], serde_json::json!([]));
}

#[cfg(not(windows))]
#[test]
fn a_cancelled_unlock_says_so_once_and_runs_nothing() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\n{}key escape\nwait 500\n{}\
         cmd vault.test.needOpen\n{}text {PASS}\nkey enter\nwait-for 15000 /vault/unlock/testOk == 1\n{}\
         cmd vault.test.needOpen\nwait 100\n{}",
        asking("unlock"),
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], serde_json::json!(["The vault is locked."]), "said once");
    assert_eq!(a["vault"]["unlock"]["testOk"], 0, "the action did not run");
    assert!(a["quickInput"].is_null(), "no second prompt");
    assert!(a["modal"].is_null());
    assert_eq!(a["vault"]["unlock"]["asking"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "open");
    assert_eq!(b["vault"]["unlock"]["testOk"], 1, "after the unlock the action ran once");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["unlock"]["testOk"], 2, "an open vault: at once, no prompt");
    assert!(c["quickInput"].is_null());
    assert_eq!(c["notifications"], serde_json::json!(["The vault is locked."]));
}

#[cfg(not(windows))]
#[test]
fn lock_locks_and_the_banner_offers_unlock() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{REFRESH}{}{}cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\n{}", unlock(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(unlock_of(&e, "a.json")["banner"], serde_json::json!([]));
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["unlock"]["banner"], serde_json::json!(["The vault is locked.", "Unlock..."]));
    assert_eq!(b["notifications"], serde_json::json!([]));
}

#[cfg(not(windows))]
#[test]
fn change_passphrase_needs_the_old_one_and_the_new_one_opens_the_next_run() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let new_steps = |e: &Env, name: &str| format!("{}{}text {NEW}\nkey enter\n{}text {NEW}\nkey enter\n", asking("set"), dump(e, name), asking("repeat"));
    let s = format!(
        "{REFRESH}cmd vault.changePassphrase\n{}{}text not the passphrase at all\nkey enter\n{}\
         wait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}{}\
         text {PASS}\nkey enter\n{}wait-for 15000 /vault/file/state == \"open\"\n{}",
        asking("old"),
        dump(&e, "o.json"),
        new_steps(&e, "n.json"),
        asking("old"),
        dump(&e, "w.json"),
        new_steps(&e, "n2.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "o.json")["quickInput"]["message"], "Current vault passphrase");
    assert_eq!(state(&e, "n.json")["quickInput"]["message"], "New vault passphrase (at least 8 characters)");
    let w = state(&e, "w.json");
    assert_eq!(w["vault"]["file"]["state"], "locked", "a wrong old passphrase changes nothing");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["unlock"]["asking"], Value::Null);
    assert!(b["quickInput"].is_null());
    assert_eq!(b["notifications"], serde_json::json!([]));

    // the next run: the old passphrase no longer opens it, the new one does
    let s = format!(
        "{REFRESH}cmd vault.unlock\n{}text {PASS}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\ntext {NEW}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n{}",
        asking("unlock"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "c.json")["vault"]["file"]["state"], "open");
}

/// Flip one byte of `vault.bin` at `at` (negative: from the end).
#[cfg(not(windows))]
pub(crate) fn flip(e: &Env, at: isize) {
    let p = vault_dir(e).join("vault.bin");
    let mut b = std::fs::read(&p).unwrap();
    let i = if at < 0 { (b.len() as isize + at) as usize } else { at as usize };
    b[i] ^= 0x5a;
    std::fs::write(&p, b).unwrap();
}

#[cfg(not(windows))]
#[test]
fn a_damaged_vault_shows_the_reason_and_start_over_keeps_the_old_file() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    flip(&e, 0); // the header's magic
    let s = format!(
        "{REFRESH}cmd vault.unlock\nwait 300\n{}cmd vault.startOver\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 15000 /vault/file/state == \"none\"\n{}",
        dump(&e, "a.json"),
        dump(&e, "m.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["file"]["state"], "failed");
    let why = a["vault"]["file"]["reason"].as_str().unwrap().to_string();
    assert!(why.contains("damaged"), "{why}");
    let failed = format!("The vault could not be opened: {why}");
    assert_eq!(a["vault"]["unlock"]["banner"], serde_json::json!([failed, "Open Folder", "Start Over..."]));
    assert!(a["quickInput"].is_null(), "no passphrase prompt for a vault that cannot open");
    assert_eq!(a["notifications"], serde_json::json!([failed]), "unlock says why");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], "Start over with an empty vault?");
    assert_eq!(
        m["detail"],
        format!(
            "The current vault file is kept beside the new one as vault.bin.damaged-{} (a number is added if that name is taken). Every stored key must be entered again. If the vault's key is in the system keyring, its entry is kept and the new vault gets one of its own, so the kept file can still be opened.",
            ferrum_vault::today_utc()
        )
    );
    assert_eq!(m["buttons"], serde_json::json!(["Start Over", "Cancel"]));
    assert_eq!(m["irreversible"], serde_json::json!(["Start Over"]));
    assert_eq!(m["default"], "Cancel");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "none");
    assert_eq!(b["vault"]["unlock"]["banner"], serde_json::json!(["No system keyring was found. Protect the vault with a passphrase", "Set Passphrase..."]));
    let kept: Vec<String> = std::fs::read_dir(vault_dir(&e)).unwrap().filter_map(|d| d.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("vault.bin.damaged-")).collect();
    assert_eq!(kept.len(), 1, "the old file is kept: {kept:?}");
    assert!(!vault_dir(&e).join("vault.bin").exists());
}

#[cfg(not(windows))]
#[test]
fn a_damaged_ciphertext_reads_as_a_wrong_passphrase() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    flip(&e, -1); // the last byte: the cipher's tag
    let s = format!(
        "{REFRESH}{}cmd vault.unlock\n{}text {PASS}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}",
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["vault"]["file"]["state"], "locked", "the header still reads");
    let b = state(&e, "b.json");
    assert_eq!(b["vault"]["file"]["state"], "locked", "the cipher cannot tell a damaged body from a wrong passphrase");
    assert_eq!(b["vault"]["unlock"]["asking"], "unlock");
}

#[test]
fn no_dump_of_these_flows_holds_the_passphrase() {
    let e = env();
    let mut s = String::new();
    let mut n = 0;
    let mut d = |s: &mut String| {
        n += 1;
        s.push_str(&dump(&e, &format!("f{n}.json")));
    };
    if cfg!(windows) {
        seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
        s.push_str(REFRESH);
        s.push_str("cmd vault.changePassphrase\nwait 300\n");
        d(&mut s);
        s.push_str("cmd vault.test.needOpen\nwait-for 15000 /vault/unlock/testOk == 1\n");
        d(&mut s);
    } else {
        // set (the first value held while the second is typed), lock, unlock (wrong, then
        // right), change (old, new, again), needOpen
        s.push_str(REFRESH);
        s.push_str("cmd vault.setPassphrase\nwait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n");
        s.push_str(&asking("set"));
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\n");
        s.push_str(&asking("repeat"));
        d(&mut s);
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /vault/file/state == \"open\"\n");
        d(&mut s);
        s.push_str("cmd vault.lock\nwait-for 15000 /vault/file/state == \"locked\"\ncmd vault.unlock\n");
        s.push_str(&asking("unlock"));
        s.push_str(&format!("text {NEW}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n"));
        d(&mut s);
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /vault/file/state == \"open\"\n");
        d(&mut s);
        s.push_str("cmd vault.changePassphrase\n");
        s.push_str(&asking("old"));
        s.push_str(&format!("text {PASS}\nkey enter\n"));
        s.push_str(&asking("set"));
        d(&mut s);
        s.push_str(&format!("text {NEW}\nkey enter\n"));
        s.push_str(&asking("repeat"));
        s.push_str(&format!("text {NEW}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /vault/unlock/asking == null\nwait 300\n");
        d(&mut s);
        s.push_str("cmd vault.test.needOpen\nwait-for 15000 /vault/unlock/testOk == 1\n");
        d(&mut s);
    }
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let mut seen = 0;
    // every file the run left under the root (dumps, config, state, logs, session,
    // journal), except the script itself
    let mut files = 0;
    for p in walk(&e.root) {
        if p == e.root.join("script.txt") {
            continue;
        }
        files += 1;
        let bytes = std::fs::read(&p).unwrap();
        for secret in [PASS, NEW, "horse battery", "passphrase 2026"] {
            assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "{} holds a passphrase", p.display());
        }
        if p.parent() == Some(e.root.as_path()) && p.extension().is_some_and(|x| x == "json") {
            let v: Value = serde_json::from_slice(&bytes).unwrap();
            let u = &v["vault"]["unlock"];
            let keys: Vec<&String> = u.as_object().expect("/vault/unlock").keys().collect();
            assert_eq!(keys, ["asking", "banner", "testAborted", "testOk"], "{}: only these keys", p.display());
            seen += 1;
        }
    }
    assert_eq!(seen, n, "every dump was read");
    assert!(files > n + 2, "the config and state files were read too: {files}");
    assert!(out.find(PASS).is_none() && out.find(NEW).is_none(), "nor the app's output");
}

/// Every file below `d`.
fn walk(d: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[cfg(not(windows))]
#[test]
fn an_action_without_a_vault_sets_the_passphrase_then_runs() {
    let e = env();
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\n{SET_DIALOG_OK}{}text {PASS}\nkey enter\n{}text {PASS}\nkey enter\nwait-for 15000 /vault/unlock/testOk == 1\nwait 200\n{}",
        asking("set"),
        asking("repeat"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["vault"]["unlock"]["testOk"], 1, "the action ran once");
    assert_eq!(a["vault"]["unlock"]["testAborted"], 0);
    assert_eq!(a["vault"]["file"]["state"], "open");
    assert_eq!(a["notifications"], serde_json::json!([]));
    assert_eq!(VaultFile::probe(&vault_dir(&e)).unwrap(), Some(KeyKind::Passphrase));
}

#[cfg(not(windows))]
#[test]
fn a_cancelled_set_passphrase_says_so_once_and_runs_nothing() {
    let e = env();
    // the dialog's Cancel (Escape), then Escape in the new-passphrase prompt
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\nwait-for 5000 /modal != null\nadvance 500\nkey escape\nwait 200\n{}cmd notifications.clearAll\n\
         cmd vault.test.needOpen\n{SET_DIALOG_OK}{}key escape\nwait 200\n{}",
        dump(&e, "a.json"),
        asking("set"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], serde_json::json!(["The vault has no passphrase yet."]));
    assert_eq!(a["vault"]["unlock"]["testOk"], 0);
    assert!(a["modal"].is_null() && a["quickInput"].is_null());
    let b = state(&e, "b.json");
    assert_eq!(b["notifications"], serde_json::json!(["The vault has no passphrase yet."]), "said again for the second action (identical toasts coalesce, hence the clear)");
    assert_eq!(b["vault"]["unlock"]["testOk"], 0);
    assert!(b["quickInput"].is_null());
    assert!(!vault_dir(&e).join("vault.bin").exists());
}

#[cfg(not(windows))]
#[test]
fn an_action_on_a_failed_vault_says_why_once_and_runs_nothing() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    flip(&e, 0);
    let s = format!("{REFRESH}cmd vault.test.needOpen\nwait 300\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let why = a["vault"]["file"]["reason"].as_str().unwrap();
    assert_eq!(a["notifications"], serde_json::json!([format!("The vault could not be opened: {why}")]));
    assert_eq!(a["vault"]["unlock"]["testOk"], 0);
    assert!(a["quickInput"].is_null() && a["modal"].is_null());
}

#[cfg(not(windows))]
#[test]
fn a_replaced_vault_prompt_says_so_and_runs_nothing() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    // the palette takes the prompt's place; then a second action's prompt takes the first's
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\n{}cmd workbench.action.showCommands\nwait 200\n{}key escape\ncmd notifications.clearAll\n\
         cmd vault.test.needOpen\n{}cmd vault.test.needOpen\nwait 200\n{}text {PASS}\nkey enter\nwait-for 15000 /vault/unlock/testOk == 1\nwait 300\n{}",
        asking("unlock"),
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "b.json"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["notifications"], serde_json::json!(["The vault is locked."]), "the replaced prompt's action says it did not run");
    assert_eq!(a["quickInput"]["mode"], "commands");
    assert_eq!(a["vault"]["unlock"]["asking"], Value::Null);
    assert_eq!(a["vault"]["unlock"]["testOk"], 0);
    let b = state(&e, "b.json");
    assert_eq!(b["notifications"], serde_json::json!(["The vault is locked."]), "the first action, replaced by the second's prompt");
    assert_eq!(b["vault"]["unlock"]["asking"], "unlock", "the second action's prompt");
    let c = state(&e, "c.json");
    assert_eq!(c["vault"]["unlock"]["testOk"], 1, "only the second action ran");
    assert_eq!(c["notifications"], serde_json::json!(["The vault is locked."]));
}

#[cfg(not(windows))]
#[test]
fn start_over_is_refused_on_an_open_vault_and_without_one() {
    let e = env();
    let (code, out) = run(&e, &format!("{REFRESH}cmd vault.startOver\nwait 200\n{}", dump(&e, "n.json")));
    assert_eq!(code, 0, "{out}");
    let n = state(&e, "n.json");
    assert_eq!(n["notifications"], serde_json::json!(["The vault is not set up yet; there is nothing to replace."]));
    assert!(n["modal"].is_null());

    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd vault.startOver\nwait-for 5000 /modal != null\n{}advance 500\nkey escape\nwait 100\n{}cmd vault.startOver\nwait 200\n{}",
        dump(&e, "l.json"),
        unlock(),
        dump(&e, "o.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "l.json")["modal"]["message"], "Start over with an empty vault?", "a locked vault (a lost passphrase) may start again");
    let o = state(&e, "o.json");
    assert_eq!(o["notifications"], serde_json::json!(["The vault is open; lock it first or change its passphrase."]));
    assert!(o["modal"].is_null());
    assert_eq!(o["vault"]["file"]["state"], "open");
    assert!(vault_dir(&e).join("vault.bin").exists());
}

/// `with_vault_or`: every way the action never runs aborts it exactly once.
#[cfg(not(windows))]
#[test]
fn a_wrong_passphrase_then_escape_aborts_once() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\n{}text not the passphrase at all\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\nkey escape\nwait 500\n{}",
        asking("unlock"),
        dump(&e, "a.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let u = unlock_of(&e, "a.json");
    assert_eq!((u["testOk"].as_u64(), u["testAborted"].as_u64()), (Some(0), Some(1)), "{u}");
}

#[cfg(target_os = "linux")]
#[test]
fn cancel_on_the_set_passphrase_dialog_aborts_once() {
    let e = env();
    let s = format!("{REFRESH}cmd vault.test.needOpen\nwait-for 5000 /modal != null\nadvance 500\nkey escape\nwait 300\n{}", dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let u = unlock_of(&e, "a.json");
    assert_eq!((u["testOk"].as_u64(), u["testAborted"].as_u64()), (Some(0), Some(1)), "{u}");
}

#[cfg(target_os = "linux")]
#[test]
fn escape_on_a_new_passphrase_prompt_aborts_once() {
    let e = env();
    // the first prompt, then (a second action) the repeat prompt
    let s = format!(
        "{REFRESH}cmd vault.test.needOpen\n{SET_DIALOG_OK}{}key escape\nwait 300\n{}\
         cmd vault.test.needOpen\n{SET_DIALOG_OK}{}text {PASS}\nkey enter\n{}key escape\nwait 300\n{}",
        asking("set"),
        dump(&e, "a.json"),
        asking("set"),
        asking("repeat"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = unlock_of(&e, "a.json");
    assert_eq!((a["testOk"].as_u64(), a["testAborted"].as_u64()), (Some(0), Some(1)), "{a}");
    let b = unlock_of(&e, "b.json");
    assert_eq!((b["testOk"].as_u64(), b["testAborted"].as_u64()), (Some(0), Some(2)), "{b}");
}
