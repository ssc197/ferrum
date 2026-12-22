//! Shared by the Vault UI tests: a trusted workspace, an empty user settings file
//! and the scripted-mode runners. Portable: no symlinks, no `/bin/sh`.
#![allow(dead_code)]

// agent_shots loads this file and agent_env too: the one file is compiled in both places
#[allow(clippy::duplicate_mod)]
#[path = "../common/mod.rs"]
pub mod common;

use ferrum_vault::fake_http::{CatalogKey, Script};
use ferrum_vault::model::{Connections, FieldInfo, Instance, Reference, Template};
use ferrum_vault::seal::{Sealed, SealedInstance, sealable};
use ferrum_vault::secret::{SecretId, SecretValue};
use ferrum_vault::store::VaultDir;
use ferrum_vault::vault_file::{Change, KdfParams, NewKey, Unlock, VaultFile};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;

/// The passphrase of the vaults [`seed`] writes (outside Windows).
pub const PASS: &str = "correct horse battery staple";

/// Starts the service and waits for its first snapshot.
pub const REFRESH: &str = "cmd vault.refresh\nwait-for 15000 /vault/loaded == true\n";

/// Shows the Vault view (which starts the service) and waits for its first
/// snapshot.
pub const SHOWN: &str = "cmd workbench.view.vault\nwait-for 15000 /vault/loaded == true\n";

const CATALOGS_CSV: &str = include_str!("../../../ferrum-vault/tests/fixtures/catalogs-keys.csv");

pub struct Env {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub ws: PathBuf,
    pub cfg: PathBuf,
}

// (No `Drop` any more: the key of a key-store vault is in the test key store under `cfg`, which
// goes away with the temp directory; the OS store is never written, so nothing is deleted there.)

/// A trusted folder `ws` and an empty `settings.json`.
pub fn env() -> Env {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = ferrum_platform::paths::canonicalize(dir.path()).expect("canonical tempdir");
    let (ws, cfg) = (root.join("ws"), root.join("cfg"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join("settings.json"), "{}").unwrap();
    ferrum::trust::record_to(&cfg.join("workspace-trust.json"), &ws, true).unwrap();
    Env { _dir: dir, root, ws, cfg }
}

/// Replace the user `settings.json` [`env`] wrote with `json`.
pub fn settings(e: &Env, json: Value) {
    std::fs::write(e.cfg.join("settings.json"), serde_json::to_vec_pretty(&json).unwrap()).expect("settings.json");
}

/// [`env`] with the workspace recorded as not trusted (Restricted Mode).
pub fn env_untrusted() -> Env {
    let e = env();
    ferrum::trust::record_to(&e.cfg.join("workspace-trust.json"), &e.ws, false).unwrap();
    e
}

/// `ferrum --no-render --script` with no folder argument.
pub fn run_no_folder(e: &Env, script: &str) -> (i32, String) {
    run_in(e, script, false, false, &[])
}

fn run_with(e: &Env, script: &str, rendered: bool) -> (i32, String) {
    run_in(e, script, rendered, true, &[])
}

/// [`run`] with more environment variables, set after the harness's own.
pub fn run_with_env(e: &Env, script: &str, vars: &[(&str, &str)]) -> (i32, String) {
    run_in(e, script, false, true, vars)
}

/// [`run_rendered`] with more environment variables, set after the harness's own (so
/// `("FERRUM_LOG", "debug")` replaces its `warn`).
pub fn run_rendered_with_env(e: &Env, script: &str, vars: &[(&str, &str)]) -> (i32, String) {
    run_in(e, script, true, true, vars)
}

fn run_in(e: &Env, script: &str, rendered: bool, folder: bool, vars: &[(&str, &str)]) -> (i32, String) {
    let mut cmd = app_command(e, script, rendered, folder, vars);
    let out = common::output(&mut cmd);
    (out.status.code().unwrap_or(-1), format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// The app process [`run_in`] starts (written script, flags, environment). A
/// `FERRUM_TEST_KEYSTORE` inherited from the shell is removed: only a test's own `vars` set it.
pub fn app_command(e: &Env, script: &str, rendered: bool, folder: bool, vars: &[(&str, &str)]) -> Command {
    let script_path = e.root.join("script.txt");
    std::fs::write(&script_path, script).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    if !rendered {
        cmd.arg("--no-render");
    }
    cmd.arg("--script").arg(&script_path);
    if folder {
        cmd.arg(&e.ws);
    }
    cmd.env("FERRUM_CONFIG_DIR", &e.cfg)
        .env("FERRUM_STATE_DIR", e.root.join("state"))
        .env("FERRUM_LOG", "warn");
    // Never the real home: the view scans the agent inventory from there.
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    cmd.env("HOME", &home).env("USERPROFILE", &home);
    cmd.env_remove("FERRUM_TEST_KEYSTORE");
    // Linux and macOS, when the test process sets [`OFFER_STORE_VAR`]: the test key store Windows
    // gets by default, so a run there shows what a Windows run shows (the status row)
    if !cfg!(windows) && std::env::var_os(OFFER_STORE_VAR).is_some() {
        cmd.env("FERRUM_TEST_KEYSTORE", test_keystore_dir(e));
    }
    for (k, v) in vars {
        cmd.env(k, v);
    }
    if rendered {
        cmd.env("FERRUM_RENDERER", "software").env("FERRUM_RASTER_THREADS", "1");
    }
    cmd
}

/// [`run`] with `HOME` and `USERPROFILE` in an empty directory under the test's root: the
/// Agent Customizations view lists the user's own MCP servers and skills from there, and a
/// painted dump or a screenshot must not hold the real one's.
pub fn run_isolated(e: &Env, script: &str) -> (i32, String) {
    let home = e.root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let h = home.to_string_lossy().to_string();
    run_in(e, script, false, true, &[("HOME", &h), ("USERPROFILE", &h)])
}

/// `ferrum --no-render --script` on the workspace.
pub fn run(e: &Env, script: &str) -> (i32, String) {
    run_with(e, script, false)
}

/// [`run`] with rendering on (software renderer, one raster thread).
pub fn run_rendered(e: &Env, script: &str) -> (i32, String) {
    run_with(e, script, true)
}

/// The JSON a `dump-state <root>/<name>` of an earlier run wrote.
pub fn state(e: &Env, name: &str) -> Value {
    let t = std::fs::read_to_string(e.root.join(name)).unwrap_or_default();
    serde_json::from_str(&t).unwrap_or(Value::Null)
}

/// The script line that writes the dump `name`.
pub fn dump(e: &Env, name: &str) -> String {
    format!("dump-state {}\n", e.root.join(name).display())
}

/// `cmd <id> <args>` script line.
pub fn cmd(id: &str, args: Value) -> String {
    format!("cmd {id} {args}\n")
}

/// The user-scope vault directory (`<config>/vault/`).
pub fn vault_dir(e: &Env) -> PathBuf {
    e.cfg.join(ferrum_vault::store::DIR_NAME)
}

/// The `catalogs` template: Basic `public_key` / `secret_key`, projects, `stage`, `tst`,
/// `prod` (protected), base URL `<origin>/p/{project}/{env}`, test `GET /echo` 200-299,
/// limits 100 / s, 8 at a time, 30 s.
pub fn catalogs_template(origin: &str) -> Template {
    serde_json::from_value(json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "test": {"method": "GET", "path": "/echo", "expect": "200-299"},
        "limits": {"per_second": 100, "concurrent": 8, "timeout_secs": 30}
    }))
    .expect("the catalogs template")
}

/// Write `connections.json` (these templates, one instance per `keys` entry) and the vault
/// (the entries' values) with the library, as the app would have. Windows: a key-store
/// vault whose key is in the test key store of this config directory ([`test_keystore_dir`],
/// the store a scripted run of the app uses there). Elsewhere: a passphrase vault ([`PASS`]).
pub fn seed(e: &Env, templates: &[Template], keys: &[(&str, &[(&str, &str)])]) {
    seed_with(e, templates, keys, |dir| open_or_create_vault(e, dir))
}

/// [`seed`] with a key-store vault on every system, its key in the test key store in `ks`
/// (run the app with `FERRUM_TEST_KEYSTORE` set to `ks` to share it).
pub fn seed_key_store(e: &Env, ks: &std::path::Path, templates: &[Template], keys: &[(&str, &[(&str, &str)])]) {
    seed_with(e, templates, keys, |dir| open_or_create_key_store_vault(dir, ks))
}

fn seed_with(e: &Env, templates: &[Template], keys: &[(&str, &[(&str, &str)])], open: impl Fn(&VaultDir) -> VaultFile) {
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let mut conns = Connections::default();
    for t in templates {
        conns.add_template(t.clone()).expect("a valid template");
    }
    let today = ferrum_vault::today_utc();
    let mut changes = Vec::new();
    // What the app would have sealed: the seeded templates and instances are in the copy.
    let mut sealed = Sealed::default();
    for t in templates {
        sealed.templates.insert(t.name.clone(), sealable(t));
    }
    for (reference, fields) in keys {
        let r = Reference::parse(reference).expect("a reference");
        let mut inst = Instance::new(&r);
        for (f, v) in fields.iter() {
            inst.fields_set.insert(f.to_string(), FieldInfo { len: v.len(), changed: today.clone() });
            changes.push(Change::Set { id: SecretId::conn(&r, f), value: SecretValue::from_str_copy(v), keep_previous: false, changed: today.clone() });
        }
        sealed.instances.insert(r.to_string(), SealedInstance::of(&inst));
        conns.upsert_instance(inst).expect("a valid instance");
    }
    dir.save_connections(&conns).expect("connections.json");
    let mut vault = open(&dir);
    let mut copy = vault.sealed().cloned().unwrap_or_default();
    copy.templates.extend(sealed.templates);
    copy.instances.extend(sealed.instances);
    vault.apply_sealed(changes, Some(copy)).expect("the vault write");
}

/// A quick key: `model::quick_template` of `name` (Bearer, base
/// `<origin>/api`, reads allowed), its one instance `<name>/default` holding `key`, and the
/// switch on for the test folder `e.ws`, in the files and the sealed copy.
pub fn quick_key(e: &Env, origin: &str, name: &str, key: &str) {
    let t = ferrum_vault::model::quick_template(name, &format!("{origin}/api"), ferrum_vault::model::Auth::Bearer { token: "token".into() }, true).expect("a quick template");
    let reference = format!("{name}/default");
    seed(e, &[t], &[(&reference, &[("token", key)])]);
    let folder = e.ws.to_string_lossy().into_owned();
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let mut f = dir.load_folders().expect("folders.json");
    f.set_on(&folder, name, true);
    dir.save_folders(&f).expect("folders.json");
    let mut vault = open_or_create_vault(e, &dir);
    let mut copy = vault.sealed().cloned().unwrap_or_default();
    copy.folders.entry(folder).or_default().on.push(name.to_string());
    vault.apply_sealed(Vec::new(), Some(copy)).expect("the vault write");
}

/// The arguments an agent sends to propose
/// a kind of key, `name` at `<origin>/public/v1`, sent as an `api-key` header, with
/// one version header and an example. `origin` is `https://<host name>`: a proposal takes no
/// other (the fake server's `http://127.0.0.1:<port>` is refused by `propose::check`).
pub fn proposal(origin: &str, name: &str) -> serde_json::Map<String, Value> {
    json!({
        "name": name,
        "address": format!("{origin}/public/v1"),
        "sent_as": "header",
        "header_name": "api-key",
        "version_headers": {"api-version": "2024-02-01"},
        "example": {"method": "GET", "path": "/runs", "query_names": ["changed_since", "limit"]}
    })
    .as_object()
    .cloned()
    .expect("a JSON object")
}

/// [`proposal`] as `propose::check` takes it (the form takes nothing else from an agent).
pub fn checked_proposal(origin: &str, name: &str) -> ferrum_vault::propose::Checked {
    ferrum_vault::propose::check(&proposal(origin, name)).unwrap_or_else(|r| panic!("the proposal fixture was refused: {r:?}"))
}

/// The test key store's directory a scripted run of the app uses by default under this
/// config directory (on Windows; elsewhere the default is no store). Never the OS store.
pub fn test_keystore_dir(e: &Env) -> PathBuf {
    ferrum::vault::test_store::default_dir(&e.cfg)
}

/// Set in the test process (any value) to run the app outside Windows with the test key store
/// Windows' scripted runs get by default: the passphrase switch is then offered, as there
/// (how the Windows shift of the rows is exercised on Linux).
pub const OFFER_STORE_VAR: &str = "FERRUM_TEST_VAULT_OFFER_STORE";

/// A plain run ([`run`], [`run_isolated`], [`run_rendered`]) offers the passphrase switch: on
/// Windows (its default test key store), or with [`OFFER_STORE_VAR`] set.
pub fn store_offered_by_default() -> bool {
    cfg!(windows) || std::env::var_os(OFFER_STORE_VAR).is_some()
}

/// The status row's sentence for a vault [`seed`] wrote, in a plain run: its key in the test
/// store on Windows, a passphrase vault elsewhere; None where no store is offered.
pub fn seeded_form() -> Option<String> {
    let store = ferrum::vault::protect::store_name(cfg!(windows));
    store_offered_by_default().then(|| if cfg!(windows) { format!("Key kept in {store}.") } else { "Unlocks with your passphrase.".to_string() })
}

/// The status row's sentence with no vault yet, in a plain run (None where no store is offered).
pub fn new_vault_form() -> Option<String> {
    store_offered_by_default().then(|| format!("A new vault's key is kept in {}.", ferrum::vault::protect::store_name(cfg!(windows))))
}

/// The rows the status row takes above the tree of a vault [`seed`] wrote, in a plain run: what a
/// row index of the tree shifts by (0 where no store is offered).
pub fn status_rows() -> usize {
    seeded_form().map_or(0, |s| ferrum::vault::unlock::banner_lines(&s))
}

/// A dumped tree `list` without the status row's rows on top: the first [`status_rows`] rows must
/// be of kind Status; the rest come back, indexed as the tree was before the status row.
pub fn below_status(list: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let n = status_rows();
    assert!(list.len() >= n && list[..n].iter().all(|r| r["kind"] == "Status"), "the status row's {n} rows on top: {list:?}");
    list[n..].to_vec()
}

/// `text` and the status row's sentence after it, as the status item's tooltip has them.
pub fn with_form(text: &str, form: Option<String>) -> String {
    match form {
        Some(f) => format!("{text} {f}"),
        None => text.to_string(),
    }
}

/// The app on the workspace (`--no-render --script`) with the test key store of this config
/// directory ([`test_keystore_dir`]) on every system: `FERRUM_TEST_KEYSTORE` names it, so a
/// key-store vault and the passphrase switch are offered as on Windows. Never the OS store.
pub fn run_with_store(e: &Env, script: &str) -> (i32, String) {
    let dir = test_keystore_dir(e).to_string_lossy().into_owned();
    run_in(e, script, false, true, &[("FERRUM_TEST_KEYSTORE", &dir)])
}

/// The app on the workspace with no key store at all (`FERRUM_TEST_KEYSTORE=none`) on every
/// system, Windows included: the vault is a passphrase vault and no store is offered.
pub fn run_without_store(e: &Env, script: &str) -> (i32, String) {
    run_in(e, script, false, true, &[("FERRUM_TEST_KEYSTORE", "none")])
}

/// A collaboration guest window that runs `guest_script` once it joined a host window of this
/// workspace. The host runs with [`run_with_store`]'s store and accepts the guest; the guest
/// window has no store at all (`FERRUM_TEST_KEYSTORE=none`) and a config directory of its own.
/// Returns the guest's exit code and output, after the host's (which must exit cleanly).
pub fn run_guest_with_store(e: &Env, guest_script: &str) -> (i32, String) {
    use std::time::{Duration, Instant};
    let mut host_settings: Value = serde_json::from_str(&std::fs::read_to_string(e.cfg.join("settings.json")).unwrap_or_default()).unwrap_or_else(|_| json!({}));
    host_settings["ferrum.collab.userName"] = json!("Sam");
    settings(e, host_settings);
    let guest_cfg = e.root.join("guest-cfg");
    std::fs::create_dir_all(&guest_cfg).unwrap();
    std::fs::write(guest_cfg.join("settings.json"), json!({"ferrum.collab.userName": "Guest"}).to_string()).unwrap();
    let link_file = e.root.join("link.txt");
    let _ = std::fs::remove_file(&link_file);
    let store = test_keystore_dir(e).to_string_lossy().into_owned();
    let window = |name: &str, cfg: &std::path::Path, script: String, args: Vec<std::ffi::OsString>, store: &str| {
        let sp = e.root.join(format!("{name}-script.txt"));
        std::fs::write(&sp, script).unwrap();
        let home = e.root.join(format!("{name}-home"));
        std::fs::create_dir_all(&home).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
        cmd.arg("--no-render").arg("--script").arg(&sp).args(args);
        cmd.env("FERRUM_CONFIG_DIR", cfg)
            .env("FERRUM_STATE_DIR", cfg.join("state"))
            .env("FERRUM_LOG", "warn")
            .env("FERRUM_TEST_COLLAB", "1")
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("FERRUM_TEST_KEYSTORE", store);
        cmd
    };
    let host_script = format!(
        "settle\ncmd ferrum.collab.start {{\"linkFile\": \"{}\"}}\nwait-for 30000 /collab/pending/0/name == \"Guest\"\ncmd ferrum.collab.accept\nwait-for 30000 /collab/participants >= 2\nwait-for 90000 /collab/participants <= 1\n",
        link_file.display()
    );
    let mut host = window("host", &e.cfg, host_script, vec![e.ws.clone().into_os_string()], &store);
    std::thread::scope(|s| {
        let h = s.spawn(move || common::output(&mut host));
        let deadline = Instant::now() + Duration::from_secs(90);
        let link = loop {
            if let Ok(l) = std::fs::read_to_string(&link_file)
                && l.ends_with('\n')
            {
                break l.trim().to_string();
            }
            assert!(Instant::now() < deadline && !h.is_finished(), "the host wrote no link");
            std::thread::sleep(Duration::from_millis(20));
        };
        let joined = "wait-for 30000 /collab/phase == \"connected\"\nwait-for 30000 /remote/state == \"connected\"\nwait-for 20000 /workspace != null\nsettle\n";
        let mut guest = window("guest", &guest_cfg, format!("{joined}{guest_script}"), vec!["--join".into(), link.into()], "none");
        let g = common::output(&mut guest);
        let h = h.join().expect("the host's runner");
        let text = |o: &std::process::Output| format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert_eq!(h.status.code(), Some(0), "the host window: {}", text(&h));
        (g.status.code().unwrap_or(-1), text(&g))
    })
}

/// The current item of [`run_with_store`]'s store (None: no item).
pub fn store_item(e: &Env) -> Option<Vec<u8>> {
    std::fs::read(test_keystore_dir(e).join("current")).ok()
}

/// The legacy item (of before the rename to Vault) behind [`store_item`] (None: no item).
pub fn legacy_item(e: &Env) -> Option<Vec<u8>> {
    std::fs::read(test_keystore_dir(e).join("legacy")).ok()
}

/// Write `value` as the current item of [`run_with_store`]'s store (a foreign item, a planted
/// one), as the app's store writes it.
pub fn put_store_item(e: &Env, value: &[u8]) {
    use ferrum_vault::keystore::KeyStore;
    ferrum::vault::test_store::FileKeyStore::new(&test_keystore_dir(e)).store(value).expect("the test store's item");
}

/// Make the store's `which` calls ("store", "delete" or "load") fail (`on`) or work again,
/// for every process that uses [`run_with_store`]'s store (its file `fail-<which>`).
pub fn store_fault(e: &Env, which: &str, on: bool) {
    assert!(["store", "delete", "load"].contains(&which), "store_fault: {which} is not store, delete or load");
    let dir = test_keystore_dir(e);
    let path = dir.join(format!("fail-{which}"));
    if on {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, b"").unwrap();
    } else {
        match std::fs::remove_file(&path) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => panic!("store_fault: {err}"),
            _ => {}
        }
    }
}

/// An empty key-store vault on every system, its key in [`run_with_store`]'s store.
pub fn seed_key_store_vault(e: &Env) {
    seed_key_store(e, &test_keystore_dir(e), &[], &[]);
}

/// Windows: a key-store vault in [`test_keystore_dir`]. Elsewhere: a passphrase vault. (No
/// branch of the harness builds the OS store.)
fn open_or_create_vault(e: &Env, dir: &VaultDir) -> VaultFile {
    if cfg!(windows) {
        open_or_create_key_store_vault(dir, &test_keystore_dir(e))
    } else {
        open_or_create_passphrase_vault(dir)
    }
}

/// Change the sealed copy of the vault [`seed`] wrote; `f` gets it and the test folder's name.
pub fn edit_copy(e: &Env, f: impl FnOnce(&mut Sealed, &str)) {
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let mut vault = open_or_create_vault(e, &dir);
    let mut copy = vault.sealed().cloned().unwrap_or_default();
    f(&mut copy, &e.ws.to_string_lossy());
    vault.apply_sealed(Vec::new(), Some(copy)).expect("the vault write");
}

/// A key-store vault whose key is in the test key store in `ks`.
fn open_or_create_key_store_vault(dir: &VaultDir, ks: &std::path::Path) -> VaultFile {
    let ks = ferrum::vault::test_store::FileKeyStore::new(ks);
    match VaultFile::probe(dir.root()).expect("probe") {
        Some(_) => VaultFile::open(dir.root(), Unlock::KeyStore(&ks)).expect("open the vault"),
        None => VaultFile::create(dir.root(), NewKey::KeyStore(&ks)).expect("create the vault"),
    }
}

fn open_or_create_passphrase_vault(dir: &VaultDir) -> VaultFile {
    let pass = SecretValue::from_str_copy(PASS);
    match VaultFile::probe(dir.root()).expect("probe") {
        Some(_) => VaultFile::open(dir.root(), Unlock::Passphrase(&pass)).expect("open the vault"),
        None => VaultFile::create(dir.root(), NewKey::Passphrase(&pass, KdfParams { m_kib: 64, t: 1, p: 1 })).expect("create the vault"),
    }
}

/// `connections.json` only (no vault): `templates` templates `t<n>` (the catalogs shape:
/// `stage`, `tst`, `prod`), each with `projects` projects `p<n>-abcdefghijklmnopqrstuvwxyz`
/// in the three environments, every `fields_set` filled. Returns the instance count.
pub fn seed_many(e: &Env, templates: usize, projects: usize) -> usize {
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let mut conns = Connections::default();
    let today = ferrum_vault::today_utc();
    for t in 0..templates {
        let mut tpl = catalogs_template("http://127.0.0.1:9");
        tpl.name = format!("t{t}");
        conns.add_template(tpl).expect("a valid template");
    }
    // pushed, not upserted (an upsert looks every earlier instance up); the save validates
    for t in 0..templates {
        for p in 0..projects {
            for env in ["stage", "tst", "prod"] {
                let r = Reference::new(&format!("t{t}"), Some(&format!("p{p}-abcdefghijklmnopqrstuvwxyz")), env).expect("a reference");
                let mut inst = Instance::new(&r);
                for f in ["public_key", "secret_key"] {
                    inst.fields_set.insert(f.to_string(), FieldInfo { len: 24, changed: today.clone() });
                }
                conns.instances.push(inst);
            }
        }
    }
    dir.save_connections(&conns).expect("connections.json");
    conns.instances.len()
}

/// [`seed`] with the catalogs template and the fixture's 150 key pairs (the import file).
pub fn seed_catalogs(e: &Env, origin: &str) -> Vec<CatalogKey> {
    let (_, keys) = Script::catalogs(CATALOGS_CSV);
    let refs: Vec<String> = keys.iter().map(|k| format!("catalogs/{}/{}", k.project, k.env)).collect();
    let pairs: Vec<[(&str, &str); 2]> = keys.iter().map(|k| [("public_key", k.public_key.as_str()), ("secret_key", k.secret_key.as_str())]).collect();
    let entries: Vec<(&str, &[(&str, &str)])> = refs.iter().zip(&pairs).map(|(r, p)| (r.as_str(), &p[..])).collect();
    seed(e, &[catalogs_template(origin)], &entries);
    keys
}

/// The state-showing fixture: `catalog` stage (tested ok, once run), tst (tested, 401: it
/// holds stage's pair), prod (no secret key: "no keys") and another project's protected prod
/// (both keys, not tested: the ●). `keys` are the catalogs fixture's pairs, `origin` the fake
/// server's. Returns the other project's name.
pub fn seed_states(e: &Env, keys: &[CatalogKey], origin: &str) -> String {
    let key = |p: &str, env: &str| keys.iter().find(|k| k.project == p && k.env == env).unwrap_or_else(|| panic!("{p}/{env}")).clone();
    let (stage, prod) = (key("catalog", "stage"), key("catalog", "prod"));
    let other = keys.iter().find(|k| k.project != "catalog" && k.env == "prod").expect("another project").clone();
    seed(
        e,
        &[catalogs_template(origin)],
        &[
            ("catalogs/catalog/stage", &[("public_key", &stage.public_key), ("secret_key", &stage.secret_key)]),
            ("catalogs/catalog/tst", &[("public_key", &stage.public_key), ("secret_key", &stage.secret_key)]),
            ("catalogs/catalog/prod", &[("public_key", &prod.public_key)]),
            (&format!("catalogs/{}/prod", other.project), &[("public_key", &other.public_key), ("secret_key", &other.secret_key)]),
        ],
    );
    other.project
}

/// The script lines that show [`seed_states`]'s tree: the vault open, both projects
/// expanded, stage and tst tested (✓, ✕), stage selected with its details. Ends painted.
pub fn show_states(other: &str) -> String {
    let ended = "wait-for 60000 /vault/tests/running == false\nsettle\nwait 200\n";
    format!(
        "{SHOWN}{}wait-for 15000 /vault/tree/painted > 0\n{}{}{}{ended}{}{ended}{}wait 200\nsettle\n",
        unlock(),
        cmd("vault.test.toggle", json!({"key": "p:catalogs/catalog"})),
        cmd("vault.test.toggle", json!({"key": format!("p:catalogs/{other}")})),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/stage"})),
        cmd("vault.test", json!({"key": "i:catalogs/catalog/tst"})),
        cmd("vault.test.select", json!({"key": "i:catalogs/catalog/stage"})),
    )
}

/// The script lines that open the vault [`seed`] wrote: nothing on Windows (the key store
/// opens it); elsewhere the passphrase prompt.
pub fn unlock() -> String {
    if cfg!(windows) {
        String::new()
    } else {
        format!("cmd vault.unlock\nwait-for 5000 /quickInput/mode == \"secret\"\ntext {PASS}\nkey enter\nwait-for 15000 /vault/file/state == \"open\"\n")
    }
}

/// The ids of the secrets in the vault [`seed`] wrote (opened with the library).
pub fn vault_ids(e: &Env) -> Vec<String> {
    let dir = VaultDir::open(&e.cfg, &ferrum_vault::keystore::MemoryKeyStore::new()).expect("the vault directory");
    let vault = open_or_create_vault(e, &dir);
    vault.ids().map(|i| i.as_str().to_string()).collect()
}

/// `connections.json` as JSON.
pub fn connections_json(e: &Env) -> Value {
    let t = std::fs::read_to_string(vault_dir(e).join("connections.json")).expect("connections.json");
    serde_json::from_str(&t).expect("connections.json is JSON")
}

/// Rewrite `connections.json` (after [`seed`]: keys the model does not know land in the
/// `extra` maps).
pub fn write_connections_json(e: &Env, v: &Value) {
    std::fs::write(vault_dir(e).join("connections.json"), serde_json::to_vec_pretty(v).unwrap()).expect("connections.json");
}

/// The script lines that answer the vault prompt an action opened (nothing on Windows:
/// the key store opens the vault).
pub fn answer_unlock() -> String {
    if cfg!(windows) {
        String::new()
    } else {
        format!("wait-for 5000 /quickInput/mode == \"secret\"\ntext {PASS}\nkey enter\n")
    }
}

/// `raw.sh OUT FILE`: the request in FILE, `@T@` its address's path and `@H@` its host, sent as it
/// is by a program of a Vault terminal; the whole answer in OUT, complete once OUT is there.
pub const RAW: &str = r#"out=$1; url=${FERRUM_VAULT_URL#http://}; at=${url%%/*}; path=/${url#*/}
req=$(cat "$2"; echo .); req=${req%.}; req=${req//@T@/$path}; req=${req//@H@/$at}
trap '' PIPE
exec 3<>"/dev/tcp/${at%:*}/${at#*:}"
printf '%s' "$req" >&3 2>/dev/null
cat <&3 >"$out.part" 2>/dev/null
mv "$out.part" "$out"
"#;

/// Requests of a Vault terminal that are refused for a reason of their own, each with `key` in
/// it: (a name for its files, the request, the status without the key).
pub fn refused_with(key: &str) -> Vec<(&'static str, String, u16)> {
    let head = |line: &str, more: &str| format!("{line} HTTP/1.1\r\nHost: @H@\r\n{more}\r\n");
    let auth = format!("Authorization: Bearer {key}\r\n");
    let body = format!("{{\"name\":\"x\",\"note\":\"{key}\"}}");
    let n = body.len();
    vec![
        ("propose-header", head("POST @T@/_propose", &auth), 403),
        ("propose-body", head("POST @T@/_propose", &format!("Content-Type: application/json\r\nContent-Length: {n}\r\n")) + &body, 403),
        ("propose-get", head(&format!("GET @T@/_propose?k={key}"), ""), 403),
        ("propose-rest", head("POST @T@/_propose/x", &auth), 404),
        ("write", head("POST @T@/staging-api/echo", &auth), 403),
        ("write-body", head("DELETE @T@/staging-api/echo", &format!("Content-Length: {n}\r\n")) + &body, 403),
        ("unknown-key", head("GET @T@/no-such/echo", &auth), 404),
        ("index-post", head("POST @T@", &auth), 405),
        ("bad-query", head("GET @T@/staging-api/echo?flag", &auth), 400),
        ("bad-name", head("GET @T@/Staging/echo", &auth), 404),
        ("method", head("OPTIONS @T@/staging-api/echo", &auth), 405),
        ("browser", head("GET @T@/staging-api/echo", &format!("Origin: http://localhost:3000\r\n{auth}")), 403),
        ("chunked", head("POST @T@/staging-api/echo", "Transfer-Encoding: chunked\r\n") + &format!("{n:x}\r\n{body}\r\n0\r\n\r\n"), 501),
        ("too-large", head("POST @T@/staging-api/echo", &format!("Content-Length: 99999999\r\n{auth}")), 413),
        ("not-ascii", head("GET @T@/staging-api/echo", &format!("X-User: Zo\u{eb}\r\n{auth}")), 400),
    ]
}
