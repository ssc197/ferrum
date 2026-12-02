use crate::connections_env::*;
use serde_json::Value;

#[test]
fn the_secret_prompt_shows_no_text_in_dump_state() {
    let e = env();
    let s = format!("cmd connections.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\ntext sk-canary-0123456789\n{}key enter\nwait 200\n{}", dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = std::fs::read_to_string(e.root.join("a.json")).unwrap();
    assert!(!a.contains("canary"), "the whole dump holds no part of the value");
    let a: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(a["quickInput"]["len"], 20);
    assert_eq!(a["quickInput"]["text"], "");
    assert_eq!(state(&e, "b.json")["connections"]["testSecretLen"], 20, "the callback got the value");
}

#[test]
fn a_rejected_secret_keeps_the_prompt_and_escape_closes_it() {
    let e = env();
    let s = format!(
        "cmd connections.test.secretPrompt {{}}\nwait-for 5000 /quickInput/mode == \"secret\"\nkey c x z y shift+c\nkey enter\nwait 100\n{}key escape\nwait 100\n{}",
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
    assert!(b["connections"]["testSecretLen"].is_null(), "nothing was accepted");
}

// --- the vault flows -------------------------------------------------------------

#[cfg(not(windows))]
use ferrum_connections::vault::{KeyKind, Vault};

/// The new passphrase of the change-passphrase tests (outside Windows).
const NEW: &str = "a different passphrase 2026";

/// Waits for the secret step `asking` (`set`, `repeat`, `unlock`, `old`).
fn asking(what: &str) -> String {
    format!("wait-for 5000 /connections/unlock/asking == \"{what}\"\nwait-for 5000 /quickInput/mode == \"secret\"\n")
}

/// The `/connections/unlock` part of the dump `name`.
#[cfg(not(windows))]
fn unlock_of(e: &Env, name: &str) -> Value {
    state(e, name)["connections"]["unlock"].clone()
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
        "{REFRESH}{}cmd connections.setPassphrase\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\n{}key enter\n{}text {PASS}\nkey enter\n{}text {PASS}\nkey enter\nwait-for 15000 /connections/vault/state == \"open\"\n{}",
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
    assert_eq!(a["connections"]["vault"]["state"], "none");
    assert_eq!(a["connections"]["vault"]["setup"], "passphrase");
    assert_eq!(a["connections"]["unlock"]["banner"], serde_json::json!(["No system keyring was found. Protect the vault with a passphrase", "Set Passphrase..."]));
    assert_eq!(a["connections"]["unlock"]["asking"], Value::Null);
    assert_eq!(a["connections"]["unlock"]["testOk"], 0);
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], "Protect the vault with a passphrase?");
    let why = a["connections"]["vault"]["reason"].as_str().expect("the reason there is no keyring");
    assert_eq!(
        m["detail"],
        format!("No system keyring was found ({why}). Ferrum asks for the passphrase once each time it runs. A lost passphrase cannot be recovered: the keys are gone and you start a new vault.")
    );
    assert_eq!(m["buttons"], serde_json::json!(["Set Passphrase...", "Cancel"]));
    assert_eq!(m["default"], "Cancel");
    assert_eq!(state(&e, "t.json")["modal"]["selected"], "Set Passphrase...");
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["vault"]["state"], "open");
    assert_eq!(b["connections"]["vault"]["kind"], "passphrase");
    assert_eq!(b["connections"]["unlock"]["banner"], serde_json::json!([]));
    assert_eq!(b["connections"]["unlock"]["asking"], Value::Null);
    assert!(b["quickInput"].is_null());
    assert_eq!(Vault::probe(&conn_dir(&e)).unwrap(), Some(KeyKind::Passphrase));

    // the next run starts locked and the banner offers Unlock...
    let (code, out) = run(&e, &format!("{REFRESH}{}", dump(&e, "c.json")));
    assert_eq!(code, 0, "{out}");
    let c = state(&e, "c.json");
    assert_eq!(c["connections"]["vault"]["state"], "locked");
    assert_eq!(c["connections"]["unlock"]["banner"], serde_json::json!(["The vault is locked.", "Unlock..."]));
}

#[cfg(not(windows))]
#[test]
fn a_mismatch_starts_again_and_creates_nothing() {
    let e = env();
    let s = format!(
        "{REFRESH}cmd connections.setPassphrase\n{SET_DIALOG_OK}{}text {PASS}\nkey enter\n{}text {NEW}\nkey enter\n{}{}key escape\nwait 200\n{}",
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
    assert_eq!(a["quickInput"]["message"], "New vault passphrase (at least 12 characters)", "the first prompt again");
    assert_eq!(a["quickInput"]["len"], 0);
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null());
    assert_eq!(b["connections"]["unlock"]["asking"], Value::Null);
    assert_eq!(b["connections"]["vault"]["state"], "none");
    assert_eq!(b["notifications"], serde_json::json!(["The passphrases do not match."]), "a plain Set Passphrase cancelled says nothing more");
    assert!(!conn_dir(&e).join("vault.bin").exists(), "no vault was created");
}

#[cfg(not(windows))]
#[test]
fn a_short_passphrase_is_refused_in_the_prompt() {
    let e = env();
    let s = format!("{REFRESH}cmd connections.setPassphrase\n{SET_DIALOG_OK}{}text elevenchars\nkey enter\nwait 200\n{}", asking("set"), dump(&e, "a.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    let msg = a["quickInput"]["message"].as_str().unwrap_or_default();
    assert!(msg.contains("at least 12 characters"), "{msg}");
    assert_ne!(msg, "New vault passphrase (at least 12 characters)", "the reason replaced the message");
    assert_eq!(a["quickInput"]["mode"], "secret", "the prompt stays");
    assert_eq!(a["quickInput"]["len"], 11);
    assert_eq!(a["connections"]["unlock"]["asking"], "set");
    assert!(!conn_dir(&e).join("vault.bin").exists());
}

#[cfg(not(windows))]
#[test]
fn unlock_wrong_then_right() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd connections.unlock\n{}{}text not the passphrase at all\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}text {PASS}\nkey enter\nwait-for 15000 /connections/vault/state == \"open\"\n{}",
        asking("unlock"),
        dump(&e, "p.json"),
        dump(&e, "a.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "p.json")["quickInput"]["message"], "Vault passphrase");
    let a = state(&e, "a.json");
    assert_eq!(a["connections"]["vault"]["state"], "locked");
    assert_eq!(a["connections"]["unlock"]["asking"], "unlock");
    assert_eq!(a["quickInput"]["len"], 0, "a fresh input");
    let b = state(&e, "b.json");
    assert!(b["quickInput"].is_null());
    assert_eq!(b["connections"]["unlock"]["asking"], Value::Null);
    assert_eq!(b["connections"]["unlock"]["banner"], serde_json::json!([]));
    assert_eq!(b["notifications"], serde_json::json!([]));
}

#[cfg(not(windows))]
#[test]
fn a_cancelled_unlock_says_so_once_and_runs_nothing() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!(
        "{REFRESH}cmd connections.test.needVault\n{}key escape\nwait 500\n{}\
         cmd connections.test.needVault\n{}text {PASS}\nkey enter\nwait-for 15000 /connections/unlock/testOk == 1\n{}\
         cmd connections.test.needVault\nwait 100\n{}",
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
    assert_eq!(a["connections"]["unlock"]["testOk"], 0, "the action did not run");
    assert!(a["quickInput"].is_null(), "no second prompt");
    assert!(a["modal"].is_null());
    assert_eq!(a["connections"]["unlock"]["asking"], Value::Null);
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["vault"]["state"], "open");
    assert_eq!(b["connections"]["unlock"]["testOk"], 1, "after the unlock the action ran once");
    let c = state(&e, "c.json");
    assert_eq!(c["connections"]["unlock"]["testOk"], 2, "an open vault: at once, no prompt");
    assert!(c["quickInput"].is_null());
    assert_eq!(c["notifications"], serde_json::json!(["The vault is locked."]));
}

#[cfg(not(windows))]
#[test]
fn lock_vault_locks_and_the_banner_offers_unlock() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let s = format!("{REFRESH}{}{}cmd connections.lockVault\nwait-for 15000 /connections/vault/state == \"locked\"\n{}", unlock(), dump(&e, "a.json"), dump(&e, "b.json"));
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(unlock_of(&e, "a.json")["banner"], serde_json::json!([]));
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["unlock"]["banner"], serde_json::json!(["The vault is locked.", "Unlock..."]));
    assert_eq!(b["notifications"], serde_json::json!([]));
}

#[cfg(not(windows))]
#[test]
fn change_passphrase_needs_the_old_one_and_the_new_one_opens_the_next_run() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    let new_steps = |e: &Env, name: &str| format!("{}{}text {NEW}\nkey enter\n{}text {NEW}\nkey enter\n", asking("set"), dump(e, name), asking("repeat"));
    let s = format!(
        "{REFRESH}cmd connections.changePassphrase\n{}{}text not the passphrase at all\nkey enter\n{}\
         wait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}{}\
         text {PASS}\nkey enter\n{}wait-for 15000 /connections/vault/state == \"open\"\n{}",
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
    assert_eq!(state(&e, "n.json")["quickInput"]["message"], "New vault passphrase (at least 12 characters)");
    let w = state(&e, "w.json");
    assert_eq!(w["connections"]["vault"]["state"], "locked", "a wrong old passphrase changes nothing");
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["unlock"]["asking"], Value::Null);
    assert!(b["quickInput"].is_null());
    assert_eq!(b["notifications"], serde_json::json!([]));

    // the next run: the old passphrase no longer opens it, the new one does
    let s = format!(
        "{REFRESH}cmd connections.unlock\n{}text {PASS}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\ntext {NEW}\nkey enter\nwait-for 15000 /connections/vault/state == \"open\"\n{}",
        asking("unlock"),
        dump(&e, "c.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "c.json")["connections"]["vault"]["state"], "open");
}

/// Flip one byte of `vault.bin` at `at` (negative: from the end).
#[cfg(not(windows))]
fn flip(e: &Env, at: isize) {
    let p = conn_dir(e).join("vault.bin");
    let mut b = std::fs::read(&p).unwrap();
    let i = if at < 0 { (b.len() as isize + at) as usize } else { at as usize };
    b[i] ^= 0x5a;
    std::fs::write(&p, b).unwrap();
}

#[cfg(not(windows))]
#[test]
fn a_damaged_vault_shows_the_reason_and_start_new_keeps_the_old_file() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    flip(&e, 0); // the header's magic
    let s = format!(
        "{REFRESH}cmd connections.unlock\nwait 300\n{}cmd connections.startNewVault\nwait-for 5000 /modal != null\n{}advance 500\nkey tab\nkey enter\nwait-for 15000 /connections/vault/state == \"none\"\n{}",
        dump(&e, "a.json"),
        dump(&e, "m.json"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let a = state(&e, "a.json");
    assert_eq!(a["connections"]["vault"]["state"], "failed");
    let why = a["connections"]["vault"]["reason"].as_str().unwrap().to_string();
    assert!(why.contains("damaged"), "{why}");
    let failed = format!("The vault could not be opened: {why}");
    assert_eq!(a["connections"]["unlock"]["banner"], serde_json::json!([failed, "Open Folder", "Start a New Vault..."]));
    assert!(a["quickInput"].is_null(), "no passphrase prompt for a vault that cannot open");
    assert_eq!(a["notifications"], serde_json::json!([failed]), "unlock says why");
    let m = &state(&e, "m.json")["modal"];
    assert_eq!(m["message"], "Start a new vault?");
    assert_eq!(
        m["detail"],
        format!("The current vault file is kept as vault.bin.damaged-{}. Every stored key must be entered again.", ferrum_connections::today_utc())
    );
    assert_eq!(m["buttons"], serde_json::json!(["Start a New Vault", "Cancel"]));
    assert_eq!(m["irreversible"], serde_json::json!(["Start a New Vault"]));
    assert_eq!(m["default"], "Cancel");
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["vault"]["state"], "none");
    assert_eq!(b["connections"]["unlock"]["banner"], serde_json::json!(["No system keyring was found. Protect the vault with a passphrase", "Set Passphrase..."]));
    let kept: Vec<String> = std::fs::read_dir(conn_dir(&e)).unwrap().filter_map(|d| d.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("vault.bin.damaged-")).collect();
    assert_eq!(kept.len(), 1, "the old file is kept: {kept:?}");
    assert!(!conn_dir(&e).join("vault.bin").exists());
}

#[cfg(not(windows))]
#[test]
fn a_damaged_ciphertext_reads_as_a_wrong_passphrase() {
    let e = env();
    seed(&e, &[catalogs_template("http://127.0.0.1:9")], &[("catalogs/catalog/stage", &[("public_key", "pk-0123456789"), ("secret_key", "sk-0123456789")])]);
    flip(&e, -1); // the last byte: the cipher's tag
    let s = format!(
        "{REFRESH}{}cmd connections.unlock\n{}text {PASS}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n{}",
        dump(&e, "a.json"),
        asking("unlock"),
        dump(&e, "b.json")
    );
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    assert_eq!(state(&e, "a.json")["connections"]["vault"]["state"], "locked", "the header still reads");
    let b = state(&e, "b.json");
    assert_eq!(b["connections"]["vault"]["state"], "locked", "the cipher cannot tell a damaged body from a wrong passphrase");
    assert_eq!(b["connections"]["unlock"]["asking"], "unlock");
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
        s.push_str("cmd connections.changePassphrase\nwait 300\n");
        d(&mut s);
        s.push_str("cmd connections.test.needVault\nwait-for 15000 /connections/unlock/testOk == 1\n");
        d(&mut s);
    } else {
        // set (the first value held while the second is typed), lock, unlock (wrong, then
        // right), change (old, new, again), needVault
        s.push_str(REFRESH);
        s.push_str("cmd connections.setPassphrase\nwait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n");
        s.push_str(&asking("set"));
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\n");
        s.push_str(&asking("repeat"));
        d(&mut s);
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /connections/vault/state == \"open\"\n");
        d(&mut s);
        s.push_str("cmd connections.lockVault\nwait-for 15000 /connections/vault/state == \"locked\"\ncmd connections.unlock\n");
        s.push_str(&asking("unlock"));
        s.push_str(&format!("text {NEW}\nkey enter\nwait-for 15000 /quickInput/message == \"That passphrase does not open the vault. Try again.\"\n"));
        d(&mut s);
        s.push_str(&format!("text {PASS}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /connections/vault/state == \"open\"\n");
        d(&mut s);
        s.push_str("cmd connections.changePassphrase\n");
        s.push_str(&asking("old"));
        s.push_str(&format!("text {PASS}\nkey enter\n"));
        s.push_str(&asking("set"));
        d(&mut s);
        s.push_str(&format!("text {NEW}\nkey enter\n"));
        s.push_str(&asking("repeat"));
        s.push_str(&format!("text {NEW}\n"));
        d(&mut s);
        s.push_str("key enter\nwait-for 15000 /connections/unlock/asking == null\nwait 300\n");
        d(&mut s);
        s.push_str("cmd connections.test.needVault\nwait-for 15000 /connections/unlock/testOk == 1\n");
        d(&mut s);
    }
    let (code, out) = run(&e, &s);
    assert_eq!(code, 0, "{out}");
    let mut seen = 0;
    for entry in std::fs::read_dir(&e.root).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().is_some_and(|x| x == "json") {
            let text = std::fs::read_to_string(&p).unwrap();
            for secret in [PASS, NEW, "horse battery", "passphrase 2026"] {
                assert!(!text.contains(secret), "{} holds a passphrase", p.display());
            }
            let v: Value = serde_json::from_str(&text).unwrap();
            let u = &v["connections"]["unlock"];
            let keys: Vec<&String> = u.as_object().expect("/connections/unlock").keys().collect();
            assert_eq!(keys, ["asking", "banner", "testOk"], "{}: only these keys", p.display());
            seen += 1;
        }
    }
    assert_eq!(seen, n, "every dump was read");
    assert!(out.find(PASS).is_none() && out.find(NEW).is_none(), "nor the app's output");
}
