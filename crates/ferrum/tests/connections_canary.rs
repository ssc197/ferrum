//! The canary: one scripted run through every place a secret
//! passes, with canaries in each, then proof that none of them appears in painted text,
//! dump-state, the debug log or any file but the encrypted vault.
//!
//! The word is `zq7canary`, not `canary`: the test environment reads the real user's
//! agent inventory, which holds the plain word.

#[path = "connections_env/mod.rs"]
mod connections_env;

use connections_env::*;
use ferrum_connections::fake_http::{FakeServer, Script};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The word every canary holds.
const WORD: &str = "zq7canary";
/// The passphrase (outside Windows), a typed key pair, a pasted key and a wrong passphrase.
const PASSPHRASE: &str = "zq7canary-pass-0123456789";
const TYPED_PK: &str = "pk-zq7canary-typed-0123456789";
const TYPED_SK: &str = "sk-zq7canary-typed-0123456789";
const PASTE_PK: &str = "pk-zq7canary-paste-0123456789";
const PASTE_SK: &str = "sk-zq7canary-paste-0123456789";
const WRONG: &str = "zq7canary-wrong-0123456789";

const KEY: &str = "i:catalogs/catalog/stage";
const REFERENCE: &str = "catalogs/catalog/stage";
const NOT_OPEN: &str = "That passphrase does not open the vault. Try again.";

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// The base64 text the word leaves inside any longer text, at each of the three alignments
/// (only the characters the word alone decides).
fn base64_forms() -> Vec<String> {
    (0..3)
        .map(|k| {
            let mut b = vec![b' '; k];
            b.extend_from_slice(WORD.as_bytes());
            let all = base64(&b);
            let (skip, end) = ([0, 2, 3][k], (b.len() * 8) / 6);
            all[skip..end].to_string()
        })
        .collect()
}

/// Fails when the bytes hold the word in plain, base64 (three alignments), hex (either case)
/// or percent-encoded form (the word has no byte to encode, so the plain check covers it;
/// the fully encoded `%7A%71...` spelling is checked too).
fn assert_no_canary(what: &str, bytes: &[u8]) {
    let hex: String = WORD.bytes().map(|b| format!("{b:02x}")).collect();
    let percent: String = WORD.bytes().map(|b| format!("%{b:02X}")).collect();
    let mut forms = vec![WORD.to_string(), hex.clone(), hex.to_uppercase(), percent, percent_lower()];
    forms.extend(base64_forms());
    for f in forms {
        assert!(!bytes.windows(f.len()).any(|w| w == f.as_bytes()), "{what} holds a canary (as {f})");
    }
}

fn percent_lower() -> String {
    WORD.bytes().map(|b| format!("%{b:02x}")).collect()
}

/// Every file below `d`.
fn walk(d: &Path) -> Vec<PathBuf> {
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

/// The script, and the numbers of the dumps taken while a secret prompt was open.
struct Steps {
    script: String,
    n: usize,
    prompts: Vec<usize>,
}

impl Steps {
    fn add(&mut self, lines: &str) {
        self.script += lines;
    }

    /// `dump-painted` and `dump-state` of this moment.
    fn dump(&mut self, e: &Env) -> usize {
        self.n += 1;
        self.script += &format!("dump-painted {}\n{}", e.root.join(format!("p{}.json", self.n)).display(), dump(e, &format!("s{}.json", self.n)));
        self.n
    }

    fn step(&mut self, e: &Env, lines: &str) {
        self.add(lines);
        self.dump(e);
    }

    /// A dump with a secret prompt open.
    fn prompt(&mut self, e: &Env, lines: &str) {
        self.add(lines);
        let n = self.dump(e);
        self.prompts.push(n);
    }
}

fn pick(typed: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"pick\"\ntext {typed}\nkey enter\n")
}

fn asks(field: &str) -> String {
    format!("wait-for 5000 /quickInput/mode == \"secret\"\nwait-for 5000 /quickInput/message == \"{field} for {REFERENCE}\"\n")
}

fn asking(what: &str) -> String {
    format!("wait-for 5000 /connections/unlock/asking == \"{what}\"\nwait-for 5000 /quickInput/mode == \"secret\"\n")
}

fn set(field: &str, value: Value) -> String {
    cmd("connections.form.set", json!({"field": field, "value": value}))
}

/// 150 rows (50 projects, three environments); every secret cell holds the word.
fn import_csv() -> String {
    let mut s = String::from("project,env,public_key,secret_key\n");
    for p in 0..50 {
        for env in ["stage", "tst", "prod"] {
            s += &format!("Catalog{p:02},{env},pk-{WORD}-import-{p:02}-{env},sk-{WORD}-import-{p:02}-{env}-secret\n");
        }
    }
    s
}

/// The last decoded `Authorization: Basic` pair of each request.
fn basic_decoded(auth: &str) -> String {
    let t = auth.trim_start_matches("Basic ").trim();
    let mut bits = 0u32;
    let mut n = 0;
    let mut out = Vec::new();
    for c in t.bytes().filter(|c| *c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            _ => 63,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n & 0xFF) as u8);
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn no_secret_appears_in_the_ui_the_dumps_the_logs_or_any_file_but_the_vault() {
    let csv = import_csv();
    // the fake server knows the imported pairs and the typed pair of catalog/stage
    let all = format!("{csv}catalog,stage,{TYPED_PK},{TYPED_SK}\n");
    let server = FakeServer::start(Script::catalogs(&all).0).expect("the fake server");
    let e = env();
    // the input file stays out of the tree the checks read
    std::fs::create_dir_all(e.root.join("input")).unwrap();
    std::fs::create_dir_all(e.root.join("out")).unwrap();
    let input = e.root.join("input").join("keys.csv");
    std::fs::write(&input, &csv).unwrap();
    let exported = e.root.join("out").join("templates.json");

    let mut st = Steps { script: String::new(), n: 0, prompts: Vec::new() };
    // 1. set the passphrase (outside Windows)
    st.step(&e, REFRESH);
    if !cfg!(windows) {
        st.step(&e, &format!("{}wait-for 5000 /modal != null\nadvance 500\nkey tab\nkey enter\n", cmd("connections.setPassphrase", Value::Null)));
        st.prompt(&e, &format!("{}text {PASSPHRASE}\n", asking("set")));
        st.add("key enter\n");
        st.prompt(&e, &format!("{}text {PASSPHRASE}\n", asking("repeat")));
        st.step(&e, "key enter\nwait-for 15000 /connections/vault/state == \"open\"\n");
    }
    // 2. add the template through the form (100 requests a second: Test All is quick)
    st.step(&e, &cmd("connections.addTemplate", Value::Null));
    let origin = server.origin();
    for (f, v) in [
        ("name", json!("catalogs")),
        ("description", json!("Catalog services")),
        ("base_url", json!(format!("{origin}/p/{{project}}/{{env}}"))),
        ("env.add", json!("stage")),
        ("env.add", json!("tst")),
        ("env.add", json!("prod")),
        ("auth.scheme", json!("basic")),
        ("auth.username", json!("public_key")),
        ("auth.password", json!("secret_key")),
        ("test.method", json!("GET")),
        ("test.path", json!("/echo")),
        ("limits.per_second", json!(100)),
    ] {
        st.add(&set(f, v));
    }
    st.step(&e, "");
    st.step(&e, &format!("{}wait-for 15000 /connections/counts/templates == 1\nwait-for 15000 /connections/form == null\nwait 300\n", cmd("connections.form.save", Value::Null)));
    st.step(&e, &format!("{}{}", cmd("connections.test.toggle", json!({"key": "t:catalogs"})), "wait-for 15000 /connections/tree/painted > 0\n"));
    // 3. add an instance with typed keys
    st.step(&e, &format!("{}{}wait-for 5000 /quickInput/mode == \"prompt\"\ntext catalog\nkey enter\n{}", cmd("connections.addInstance", json!({"key": "t:catalogs"})), pick("New project"), pick("stage")));
    st.prompt(&e, &format!("{}text {TYPED_PK}\n", asks("public_key")));
    st.add("key enter\n");
    st.prompt(&e, &format!("{}text {TYPED_SK}\n", asks("secret_key")));
    st.add("key enter\n");
    st.step(&e, &pick("Save and Test"));
    st.step(&e, "wait-for 15000 /connections/counts/instances == 1\nwait-for 60000 /connections/tests/running == false\nsettle\n");
    // 4. replace its keys: the user name typed, the secret key pasted from a document
    st.step(&e, &format!("cmd workbench.action.files.newUntitledFile\ntype {PASTE_SK}\nkey enter\nkey ctrl+a\nkey ctrl+c\nkey backspace\nsettle\n{}", cmd("connections.replaceKeys", json!({"key": KEY}))));
    st.prompt(&e, &format!("{}text {PASTE_PK}\n", asks("public_key")));
    st.add("key enter\n");
    st.prompt(&e, &format!("{}key ctrl+v\n", asks("secret_key")));
    st.add("key enter\n");
    st.step(&e, "wait 500\nsettle\n");
    // 5. import the 150-row file, test first
    st.step(&e, &format!("{}{}wait-for 5000 /dialog/open == true\ndialog pick {}\n", cmd("connections.importKeys", json!({"key": "t:catalogs"})), pick("Choose File"), input.display()));
    st.step(&e, &format!("wait-for 15000 /quickInput/items/0 == \"Continue\"\n{}wait-for 15000 /modal/message != null\n", pick("Continue")));
    st.step(&e, "wait-for 5000 /modal/guarded == true\nadvance 500\nkey shift+tab\nkey enter\n");
    st.step(&e, "wait-for 5000 /modal/guarded == true\nadvance 500\nkey left\nkey enter\nwait-for 15000 /connections/tests/running == true\n");
    st.step(&e, "wait-for 60000 /connections/import/last != null\nsettle\n");
    // 6. Test All
    st.step(&e, &format!("{}wait-for 5000 /connections/tests/total == 151\n", cmd("connections.test", json!({}))));
    st.step(&e, "wait-for 60000 /connections/tests/running == false\nsettle\nwait 200\n");
    // 7. select a row (its details), Show Log
    st.step(&e, &format!("{}{}settle\n", cmd("connections.test.toggle", json!({"key": "p:catalogs/catalog"})), cmd("connections.test.select", json!({"key": KEY}))));
    st.step(&e, &format!("{}wait-for 5000 /active/title == \"Connections log: catalogs/catalog\"\n", cmd("connections.showLog", json!({"key": "p:catalogs/catalog"}))));
    // 8. lock; unlock with a wrong passphrase, then the right one (outside Windows)
    if !cfg!(windows) {
        st.step(&e, &format!("{}wait-for 15000 /connections/vault/state == \"locked\"\n", cmd("connections.lockVault", Value::Null)));
        st.step(&e, &format!("{}wait-for 5000 /quickInput/mode == \"secret\"\n", cmd("connections.unlock", Value::Null)));
        st.prompt(&e, &format!("text {WRONG}\n"));
        st.prompt(&e, &format!("key enter\nwait-for 15000 /quickInput/message == \"{NOT_OPEN}\"\n"));
        st.prompt(&e, &format!("text {PASSPHRASE}\n"));
        st.step(&e, "key enter\nwait-for 15000 /connections/vault/state == \"open\"\n");
    }
    // 9. export the templates
    st.step(&e, &format!("cmd notifications.clearAll\n{}wait-for 15000 /notifications/0 != null\n", cmd("connections.exportTemplates", json!({"path": exported.display().to_string()}))));
    st.add(&format!("shot {}\n", e.root.join("final.png").display()));

    let (code, out) = run_rendered_with_env(&e, &st.script, &[("FERRUM_LOG", "debug")]);
    if code != 0 {
        let numbered: Vec<String> = st.script.lines().enumerate().map(|(i, l)| format!("{:>3} {}", i + 1, l)).collect();
        eprintln!("{}", numbered.join("\n"));
    }
    assert_eq!(code, 0, "{out}");

    // 1. the canaries are real: the fake received them
    let sent: Vec<String> = server.requests().iter().filter_map(|r| r.header("authorization").map(basic_decoded)).collect();
    assert!(sent.iter().any(|s| s.contains(WORD)), "the fake server received no canary: {} requests", sent.len());
    assert!(sent.iter().any(|s| s.contains(TYPED_SK)), "the typed pair was sent");
    assert!(sent.iter().any(|s| s.contains(PASTE_SK)), "the pasted key was sent");
    assert!(sent.iter().any(|s| s.contains("-import-")), "an imported key was sent");
    assert!(sent.len() >= 300, "the typed test, the import's 150 and Test All's 151 ran: {}", sent.len());
    let last = state(&e, &format!("s{}.json", st.n))["connections"].clone();
    assert_eq!(last["counts"]["instances"], 151, "{last}");
    assert_eq!(last["import"]["last"]["imported"], 150, "{last}");
    // the debug log was really produced
    assert!(out.contains("DEBUG"), "no debug line in the output: {}", &out[..out.len().min(400)]);

    // 2. every dump, the process's stdout and stderr (the debug log)
    let dumps = (1..=st.n).flat_map(|n| [format!("p{n}.json"), format!("s{n}.json")]).collect::<Vec<_>>();
    for d in &dumps {
        let bytes = std::fs::read(e.root.join(d)).unwrap_or_else(|_| panic!("the dump {d} was not written"));
        assert!(!bytes.is_empty(), "{d} is empty");
        assert_no_canary(d, &bytes);
    }
    assert_no_canary("the process output", out.as_bytes());

    // 3. every file the run left (the state directory, the config directory, the folder, the
    //    exported file) but the vault; the script and the input file hold the canaries by design
    let vault = conn_dir(&e).join("vault.bin");
    let (script, input_dir) = (e.root.join("script.txt"), e.root.join("input"));
    for f in walk(&e.root) {
        if f == vault || f == script || f.starts_with(&input_dir) || f.extension().is_some_and(|x| x == "png") {
            continue;
        }
        assert_no_canary(&f.display().to_string(), &std::fs::read(&f).unwrap());
    }
    assert!(walk(&e.root.join("state")).len() + walk(&e.cfg).len() > 3, "the state and config trees were walked");

    // 4. the vault itself is ciphertext
    let v = std::fs::read(&vault).expect("the vault");
    assert!(v.len() > 100);
    assert_no_canary("vault.bin", &v);

    // 5. the exported templates file, and the call log
    let ex = std::fs::read(&exported).expect("the export");
    assert!(String::from_utf8_lossy(&ex).contains("contains_no_keys"));
    assert_no_canary("the export", &ex);
    let logs = walk(&conn_dir(&e).join("log"));
    assert!(!logs.is_empty(), "the call log was written");
    for l in logs {
        assert_no_canary("the call log", &std::fs::read(l).unwrap());
    }

    // 6. /quickInput/text was "" in every dump taken while a secret prompt was open
    let min = if cfg!(windows) { 3 } else { 6 };
    assert!(st.prompts.len() >= min, "{} prompt dumps", st.prompts.len());
    let mut typed = 0;
    for n in &st.prompts {
        let q = state(&e, &format!("s{n}.json"))["quickInput"].clone();
        assert_eq!(q["mode"], "secret", "dump {n} was taken with the prompt open: {q}");
        assert_eq!(q["text"], "", "dump {n}: the prompt's text");
        if q["len"].as_u64().unwrap_or(0) > 0 {
            typed += 1;
        }
    }
    assert!(typed >= 3, "some dumps were taken with a value typed: {typed}");
}
