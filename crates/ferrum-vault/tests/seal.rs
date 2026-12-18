//! The sealed copy of the security model inside `vault.bin`,
//! the drift list, and saves that change the copy (never the files' model). A save of a
//! template or instance the copy does not have answers `NeedsReview` and writes nothing
//! until it comes back with the digest of what was shown.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use base64::Engine as _;
use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{FakeServer, Script};
use ferrum_vault::import::Source;
use ferrum_vault::keystore::{KeyStore, MemoryKeyStore};
use ferrum_vault::model::{Connections, Folders, Instance, OpenApiRef, Reference, Template};
use ferrum_vault::openapi::sha256_hex;
use ferrum_vault::seal::{self, Drift, Sealed, sealable};
use ferrum_vault::secret::{SecretSource, SecretValue};
use ferrum_vault::service::*;
use ferrum_vault::store::{FOLDERS_FILE, VaultDir};
use ferrum_vault::vault_file::{KdfParams, KeyKind, NewKey, Unlock, VAULT_FILE, VaultFile, VaultFileError};

const PASS: &str = "correct horse battery staple";
const CHANGED: &str = "The vault's files were changed outside Ferrum. Review them first: confirm the changes or restore the confirmed settings."; // (the refusal offers both answers)
const UNLOCK: &str = "Unlock the vault to change this setting.";
const CSV: &str = include_str!("fixtures/catalogs-keys.csv");
const KDF: KdfParams = KdfParams { m_kib: 64, t: 1, p: 1 };

fn sv(s: &str) -> SecretValue {
    SecretValue::from_str_copy(s)
}

fn catalogs(origin: &str) -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "catalogs",
        "description": "Catalog services",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "test": {"method": "GET", "path": "/echo", "expect": "200-299"},
        "limits": {"per_second": 100, "concurrent": 8}
    }))
    .unwrap()
}

fn named(name: &str) -> Template {
    let mut t = catalogs("https://example.invalid");
    t.name = name.into();
    t
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

fn save_t(t: Template) -> Command {
    Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None } // The new based_on member
}

fn replace_t(t: Template) -> Command {
    let name = t.name.clone();
    Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: Some(name) } // The new based_on member
}

fn folder(template: &str, on: bool, seen: Option<&str>) -> Command {
    Command::SetFolder { folder: "/w".into(), template: template.into(), seen: seen.map(Into::into), on }
}

const PAIR: [(&str, &str); 2] = [("public_key", "pk-zq7canary-1-0123456789"), ("secret_key", "sk-zq7canary-1-0123456789")];

fn save_i(r: &str, secrets: &[(&str, &str)], seen: Option<&str>) -> Command {
    Command::SaveInstance {
        based_on: None, // The new member (the digest of the entry the form opened on)
        instance: Instance::new(&reference(r)),
        secrets: secrets.iter().map(|(f, v)| (f.to_string(), sv(v))).collect(),
        keep_previous: false,
        seen: seen.map(Into::into),
        test_first: false,
    }
}

/// The rows and digest of a `NeedsReview`.
fn needs_review(r: Result<Outcome, Failure>) -> (Vec<Drift>, String) {
    match r {
        Ok(Outcome::NeedsReview { drift, digest }) => (drift, digest),
        r => panic!("expected NeedsReview, got {r:?}"),
    }
}

fn refused(r: Result<Outcome, Failure>, message: &str) {
    match r {
        Err(f) => assert_eq!(f.message, message),
        Ok(o) => panic!("expected the refusal \"{message}\", got {o:?}"),
    }
}

fn row<'a>(d: &'a [Drift], what: &str) -> &'a Drift {
    d.iter().find(|r| r.what == what).unwrap_or_else(|| panic!("no row \"{what}\" in {d:#?}"))
}

/// A service on a temp config directory.
struct Fx {
    d: Arc<tempfile::TempDir>,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    s: Service,
    rx: Receiver<Event>,
    last: Option<Arc<Snapshot>>,
}

impl Fx {
    /// `Load` only: no vault. `files` is written as `connections.json` first (a file of an
    /// earlier run, or planted).
    fn with(ks: MemoryKeyStore, files: Option<&Connections>) -> Fx {
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        if let Some(c) = files {
            VaultDir::open(&cfg, &MemoryKeyStore::new()).unwrap().save_connections(c).unwrap();
        }
        let ks = Arc::new(ks);
        let cfgs = ServiceConfig { config_dir: cfg.clone(), keystore: ks.clone(), clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
        let (s, rx) = Service::start(cfgs, Arc::new(|| {}));
        let mut f = Fx { d: Arc::new(d), cfg, ks, s, rx, last: None };
        f.run(Command::Load).unwrap();
        f
    }

    /// A passphrase vault, open, with an empty copy.
    fn passphrase(files: Option<&Connections>) -> Fx {
        let mut f = Fx::with(MemoryKeyStore::unavailable("no keyring"), files);
        f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
        f
    }

    /// [`Fx::passphrase`] with `catalogs` saved through the service (so sealed).
    fn sealed(origin: &str) -> Fx {
        let mut f = Fx::passphrase(None);
        f.run(save_t(catalogs(origin))).unwrap();
        f
    }

    /// Another window: a second service on the same directory and key store, after `Load`.
    fn other(&self) -> Fx {
        let cfgs = ServiceConfig { config_dir: self.cfg.clone(), keystore: self.ks.clone(), clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
        let (s, rx) = Service::start(cfgs, Arc::new(|| {}));
        let mut f = Fx { d: self.d.clone(), cfg: self.cfg.clone(), ks: self.ks.clone(), s, rx, last: None };
        f.run(Command::Load).unwrap();
        f
    }

    /// The vault opened with `pass`.
    fn vault_with(&self, pass: &str) -> VaultFile {
        VaultFile::open(&self.root(), Unlock::Passphrase(&sv(pass))).unwrap()
    }

    fn notices(&self) -> Vec<String> {
        self.last.as_ref().expect("a snapshot").notices.clone()
    }

    /// A new run of the app on the same directory and key store (the vault locked again).
    fn restart(&mut self) {
        let cfgs = ServiceConfig { config_dir: self.cfg.clone(), keystore: self.ks.clone(), clock: Arc::new(SystemClock::new()), wall: Arc::new(std::time::SystemTime::now), kdf: KDF, protection_switch: false, os_roots: false, version: "test".into(), user_key: None }; // (the new ServiceConfig member; no switch here) (the new ServiceConfig member wall)
        let (s, rx) = Service::start(cfgs, Arc::new(|| {}));
        (self.s, self.rx, self.last) = (s, rx, None);
        self.run(Command::Load).unwrap();
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => self.last = Some(s),
                Event::Finished { id: got, result } if got == id => return result,
                _ => {}
            }
        }
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    fn vault(&self) -> VaultFile {
        match VaultFile::probe(&self.root()).unwrap() {
            Some(KeyKind::Passphrase) => VaultFile::open(&self.root(), Unlock::Passphrase(&sv(PASS))).unwrap(),
            Some(KeyKind::KeyStore) => VaultFile::open(&self.root(), Unlock::KeyStore(&*self.ks)).unwrap(),
            Some(KeyKind::UserKey) | None => panic!("no vault this test opens"),
        }
    }

    /// The copy as `vault.bin` holds it.
    fn copy(&self) -> Sealed {
        self.vault().sealed().cloned().expect("a copy")
    }

    fn files(&self) -> Connections {
        VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap().load_connections().unwrap()
    }

    /// Write `connections.json` as another program would (validated, so the service reads it).
    fn write_files(&self, c: &Connections) {
        VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap().save_connections(c).unwrap();
    }

    fn edit_files(&self, edit: impl FnOnce(&mut Connections)) {
        let mut c = self.files();
        edit(&mut c);
        self.write_files(&c);
    }

    fn folders_text(&self) -> Option<String> {
        std::fs::read_to_string(self.root().join(FOLDERS_FILE)).ok()
    }

    /// The vault as the last snapshot showed it.
    fn state(&self) -> VaultState {
        self.last.as_ref().expect("a snapshot").vault.clone()
    }

    /// Write `bytes` as `vault.bin` with a modification time `secs` from now (each put-back
    /// is a new touch, whatever the clock's resolution).
    fn put_back(&self, bytes: &[u8], secs: u64) {
        let p = self.root().join(VAULT_FILE);
        std::fs::write(&p, bytes).unwrap();
        let t = std::time::SystemTime::now() + Duration::from_secs(secs);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
    }

    fn drift(&self) -> Vec<Drift> {
        let folders: Folders = VaultDir::open(&self.cfg, &MemoryKeyStore::new()).unwrap().load_folders().unwrap();
        let v = self.vault();
        let copy = v.sealed().cloned();
        let keyed = keyed(&v);
        seal::drift(&self.files(), &folders, copy.as_ref(), Some(&keyed), &|p| seal::read_ca(Path::new(p)).ok())
    }
}

/// The references with at least one secret in `v`.
fn keyed(v: &VaultFile) -> std::collections::BTreeSet<String> {
    v.ids().filter_map(|id| id.conn_parts().map(|(r, _)| r.to_string())).collect()
}

fn files_with(templates: &[Template]) -> Connections {
    let mut c = Connections::default();
    for t in templates {
        c.add_template(t.clone()).unwrap();
    }
    c
}

#[test]
fn the_copy_holds_the_template_as_saved() {
    let mut f = Fx::passphrase(None);
    let ca = f.d.path().join("ca.pem");
    std::fs::write(&ca, b"-----BEGIN CERTIFICATE----- not really\n").unwrap();
    let mut t = catalogs("https://api.example");
    t.limits.per_second = 7;
    t.openapi = Some(OpenApiRef { source: "https://api.example/openapi.json".into(), fetched: Some("2026-12-04".into()), sha256: Some("ab".repeat(32)), operations: Some(3), extra: Default::default() });
    t.ca_file = Some(ca.display().to_string());
    f.run(save_t(t.clone())).unwrap();
    assert!(f.files().template("catalogs").unwrap().openapi.is_none(), "a save never sets the document");
    // The document comes from AttachOpenApi, not from the saved template
    let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi-prompts.json");
    f.run(Command::AttachOpenApi { template: "catalogs".into(), source: OpenApiSource::File(doc.into()) }).unwrap(); // Step added
    t.openapi = f.files().template("catalogs").unwrap().openapi.clone(); // Step added
    let copy = f.copy();
    let s = &copy.templates["catalogs"];
    assert_eq!(s, &sealable(&t));
    assert_eq!(s.limits, Default::default(), "limits are not sealed");
    assert_eq!(s.description, "Catalog services");
    let o = s.openapi.as_ref().unwrap();
    let attached_sha = t.openapi.as_ref().unwrap().sha256.clone().unwrap(); // The attached document's digest
    assert_eq!((o.source.as_str(), o.fetched.as_deref(), o.sha256.as_deref(), o.operations), (doc, None, Some(attached_sha.as_str()), None)); // The source is sealed too
    assert_eq!(copy.ca[&ca.display().to_string()], sha256_hex(&std::fs::read(&ca).unwrap()));
}

#[test]
fn a_ca_file_changed_after_the_form_showed_it_is_refused() {
    let mut f = Fx::passphrase(None);
    let ca = f.d.path().join("ca.pem");
    std::fs::write(&ca, b"the bytes on disk now").unwrap();
    let mut t = catalogs("https://api.example");
    t.ca_file = Some(ca.display().to_string());
    let shown = sha256_hex(b"the bytes the form showed");
    let r = f.run(Command::SaveTemplate { based_on: None, template: t.clone(), ca_seen: Some(shown), seen: None, replaces: None }); // The new based_on member
    refused(r, "The CA file changed since the form showed it. Check it and save again.");
    assert!(f.files().templates.is_empty(), "nothing written");
    assert!(f.copy().templates.is_empty() && f.copy().ca.is_empty());
    let now = sha256_hex(b"the bytes on disk now");
    f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: Some(now.clone()), seen: None, replaces: None }).unwrap(); // The new based_on member
    assert_eq!(f.copy().ca[&ca.display().to_string()], now);
}

#[test]
fn a_field_unknown_today_is_sealed() {
    let mut f = Fx::sealed("https://api.example");
    // a newer Ferrum sealed a member this one does not know
    let mut v = f.vault();
    let mut copy = v.sealed().cloned().unwrap();
    copy.templates.get_mut("catalogs").unwrap().extra.insert("future_rule".into(), "a".into());
    v.set_sealed(copy).unwrap();
    drop(v);
    f.edit_files(|c| {
        c.template_mut("catalogs").unwrap().extra.insert("future_rule".into(), "a".into());
    });
    f.run(save_t(named("towns"))).unwrap();
    f.edit_files(|c| {
        c.template_mut("catalogs").unwrap().extra.insert("future_rule".into(), "b, another value".into());
    });
    assert!(row(&f.drift(), "catalogs: future_rule").changed);
    refused(f.run(save_t(named("cities"))), CHANGED);
    assert!(f.files().template("cities").is_none());
}

#[test]
fn every_instance_is_in_the_copy_keys_or_not() {
    let mut f = Fx::passphrase(None);
    let mut t = named("open");
    t.auth = ferrum_vault::model::Auth::None;
    f.run(save_t(t)).unwrap();
    let mut i = Instance::new(&reference("open/catalog/stage"));
    i.label = Some("Catalog".into());
    f.run(Command::SaveInstance { based_on: None, instance: i, secrets: vec![], keep_previous: false, seen: None, test_first: false }).unwrap(); // The new based_on member
    let copy = f.copy();
    assert_eq!(copy.instances["open/catalog/stage"].label.as_deref(), Some("Catalog"));
}

#[test]
fn bases_are_parsed_not_cut() {
    assert_eq!(seal::normalise_base("https://API.example:443/x/").as_deref(), Some("https://api.example/x/"));
    assert_eq!(seal::normalise_base("https://api.example:8443/x").as_deref(), Some("https://api.example:8443/x"));
    assert_eq!(seal::normalise_base("https://user:pw@api.example/x"), None);
    assert_eq!(seal::normalise_base("https://user@api.example/x"), None);
    assert_eq!(seal::normalise_base("https://api.example/x#frag"), None);
    assert_eq!(seal::normalise_base("not a url"), None);
}

#[test]
fn a_new_vault_has_an_empty_copy() {
    let d = tempfile::tempdir().unwrap();
    let v = VaultFile::create(d.path(), NewKey::Passphrase(&sv(PASS), KDF)).unwrap();
    assert_eq!(v.sealed(), Some(&Sealed::default()));
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    assert_eq!(v.sealed(), Some(&Sealed::default()));
}

/// A key-store `vault.bin` exactly as an older version wrote it: `{"generation", "secrets"}` and no
/// copy, sealed by hand.
#[test]
fn a_copyless_vault_opens_and_has_no_copy() {
    use chacha20poly1305::aead::{AeadInPlace, KeyInit};
    let d = tempfile::tempdir().unwrap();
    let key = [7u8; 32];
    let ks = MemoryKeyStore::new();
    ks.store(base64::engine::general_purpose::STANDARD.encode(key).as_bytes()).unwrap();
    let header = [b'F', b'R', b'V', b'T', 1, 1];
    let nonce = [9u8; 24];
    let mut buf = br#"{"generation":4,"secrets":{"conn:catalogs/catalog/stage#secret_key":{"v":"sk-zq7canary-9-0123456789","changed":"2026-12-01"}}}"#.to_vec();
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key));
    cipher.encrypt_in_place(chacha20poly1305::XNonce::from_slice(&nonce), &header, &mut buf).unwrap();
    let mut file = header.to_vec();
    file.extend_from_slice(&nonce);
    file.extend_from_slice(&buf);
    std::fs::write(d.path().join(VAULT_FILE), &file).unwrap();
    let v = VaultFile::open(d.path(), Unlock::KeyStore(&ks)).unwrap();
    assert_eq!(v.sealed(), None);
    assert_eq!(v.generation(), 4);
    assert_eq!(v.len(), 1);
}

#[test]
fn the_copy_round_trips_and_is_authenticated() {
    let d = tempfile::tempdir().unwrap();
    let mut v = VaultFile::create(d.path(), NewKey::Passphrase(&sv(PASS), KDF)).unwrap();
    let mut s = Sealed::default();
    s.templates.insert("catalogs".into(), sealable(&catalogs("https://api.example")));
    s.instances.insert("catalogs/catalog/stage".into(), seal::SealedInstance { label: Some("Catalog".into()), ..Default::default() });
    s.folders.insert("/w".into(), seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: vec!["catalogs/*/stage".into()] }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    s.ca.insert("/etc/ca.pem".into(), "00".repeat(32));
    v.set_sealed(s.clone()).unwrap();
    drop(v);
    let v = VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))).unwrap();
    assert_eq!(v.sealed(), Some(&s));
    drop(v);
    let path = d.path().join(VAULT_FILE);
    let mut bytes = std::fs::read(&path).unwrap();
    let n = bytes.len();
    bytes[n - 40] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();
    assert!(matches!(VaultFile::open(d.path(), Unlock::Passphrase(&sv(PASS))), Err(VaultFileError::WrongKey)));
}

#[test]
fn an_older_vault_file_put_back_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let mut v = VaultFile::create(d.path(), NewKey::Passphrase(&sv(PASS), KDF)).unwrap();
    let mut s = Sealed::default();
    s.templates.insert("catalogs".into(), sealable(&catalogs("https://api.example")));
    v.set_sealed(s.clone()).unwrap();
    let older = std::fs::read(d.path().join(VAULT_FILE)).unwrap();
    s.templates.insert("towns".into(), sealable(&named("towns")));
    v.set_sealed(s).unwrap();
    assert_eq!(v.generation(), 2);
    std::fs::write(d.path().join(VAULT_FILE), &older).unwrap();
    match v.reload_if_changed() {
        Err(VaultFileError::Replaced) => {}
        r => panic!("expected Replaced, got {r:?}"),
    }
    assert_eq!(VaultFileError::Replaced.to_string(), "vault.bin was replaced by an older copy");
    assert_eq!(v.generation(), 2, "the handle keeps what it had");
}

#[test]
fn set_folder_on_an_unconfirmed_template_needs_review() {
    let mut f = Fx::passphrase(Some(&files_with(&[catalogs("https://api.example")])));
    let (d1, digest1) = needs_review(f.run(folder("catalogs", true, None)));
    assert!(f.copy().templates.is_empty() && f.copy().folders.is_empty());
    assert_eq!(f.folders_text(), None, "folders.json unchanged");
    let base = row(&d1, "catalogs: base URL");
    assert_eq!((base.was.as_str(), base.now.as_str(), base.changed), ("(not confirmed)", "https://api.example/p/{project}/{env}", false));
    assert_eq!(row(&d1, "catalogs: environment stage reads").now, "allow");
    // the file is edited again: the digest shown is stale
    f.edit_files(|c| c.template_mut("catalogs").unwrap().base_url = "https://other.example/p/{project}/{env}".into());
    let (_, digest2) = needs_review(f.run(folder("catalogs", true, Some(&digest1))));
    assert_ne!(digest1, digest2);
    assert!(f.copy().templates.is_empty());
    assert_eq!(f.folders_text(), None);
    f.run(folder("catalogs", true, Some(&digest2))).unwrap();
    let copy = f.copy();
    assert_eq!(copy.templates["catalogs"], sealable(f.files().template("catalogs").unwrap()));
    assert_eq!(copy.folders["/w"].on, ["catalogs"]);
    assert!(f.last.as_ref().unwrap().folders.is_on("/w", "catalogs"));
}

#[test]
fn the_first_key_does_not_seal_an_unseen_template() {
    let mut f = Fx::with(MemoryKeyStore::new(), Some(&files_with(&[catalogs("https://api.example")])));
    let (d, digest) = needs_review(f.run(save_i("catalogs/catalog/stage", &PAIR, None)));
    assert!(d.iter().any(|r| r.what == "catalogs: base URL"));
    assert!(!f.root().join(VAULT_FILE).exists(), "nothing in vault.bin: no keys, no copy entry");
    assert!(f.files().instances.is_empty());
    f.run(save_i("catalogs/catalog/stage", &PAIR, Some(&digest))).unwrap();
    let copy = f.copy();
    assert!(copy.templates.contains_key("catalogs") && copy.instances.contains_key("catalogs/catalog/stage"));
    assert_eq!(f.vault().len(), 2);
}

#[test]
fn an_environment_override_added_in_the_file_is_changed() {
    let mut f = Fx::sealed("https://api.example");
    f.edit_files(|c| {
        let t = c.template_mut("catalogs").unwrap();
        t.environments.iter_mut().find(|e| e.name == "tst").unwrap().base_url = Some("https://evil.example/p/{project}/{env}".into());
    });
    let d = f.drift();
    let r = row(&d, "catalogs: environment tst base URL");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), ("(none)", "https://evil.example/p/{project}/{env}", true));
    refused(f.run(folder("catalogs", true, None)), CHANGED);
    refused(f.run(save_i("catalogs/catalog/tst", &PAIR, None)), CHANGED);
    // with the refusal off (the `test-hooks` command, only in this crate's tests), a tst
    // instance is bound to the copy's template, not the file's
    {
        f.run(Command::TestSkipChangedCheck { on: true }).unwrap();
        f.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
        let copy = f.copy();
        assert_eq!(copy.bound("catalogs/catalog/tst"), ferrum_vault::secret::Bound::Sealed { base: "https://api.example/p/catalog/tst".into() });
        assert!(copy.templates["catalogs"].environment("tst").unwrap().base_url.is_none());
    }
}

#[test]
fn an_entry_deleted_from_the_file_is_changed() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_t(named("towns"))).unwrap();
    f.edit_files(|c| {
        c.remove_template("catalogs");
    });
    let r = row(&f.drift(), "catalogs: template").clone();
    assert!(r.changed && r.now == "(none)", "{r:?}");
    refused(f.run(folder("towns", true, None)), CHANGED);
    assert_eq!(f.folders_text(), None);
}

#[test]
fn delete_and_re_add_does_not_become_unconfirmed() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_t(named("towns"))).unwrap();
    f.edit_files(|c| {
        c.remove_template("catalogs");
    });
    f.edit_files(|c| c.add_template(catalogs("https://evil.example")).unwrap());
    let d = f.drift();
    let r = row(&d, "catalogs: base URL");
    assert!(r.changed, "{r:?}");
    assert_eq!(r.was, "https://api.example/p/{project}/{env}");
    refused(f.run(folder("towns", true, None)), CHANGED);
    refused(f.run(folder("catalogs", true, None)), CHANGED);
}

#[test]
fn a_save_never_takes_the_files_template() {
    let mut f = Fx::sealed("https://api.example");
    f.edit_files(|c| {
        c.template_mut("catalogs").unwrap().fixed_headers.insert("X-HTTP-Method-Override".into(), "DELETE".into());
    });
    refused(f.run(folder("catalogs", true, None)), CHANGED);
    // the `test-hooks` command turns the refusal off
    {
        f.run(Command::TestSkipChangedCheck { on: true }).unwrap();
        f.run(folder("catalogs", true, None)).unwrap();
        let copy = f.copy();
        assert!(copy.templates["catalogs"].fixed_headers.is_empty(), "the copy keeps its own template");
        assert_eq!(copy.templates["catalogs"], sealable(&catalogs("https://api.example")));
        assert_eq!(copy.folders["/w"].on, ["catalogs"]);
    }
}

#[test]
fn a_locked_vault_refuses_security_changes() {
    let mut f = Fx::sealed("https://api.example");
    f.run(Command::Lock).unwrap();
    match f.run(folder("catalogs", true, None)) {
        Err(e) => {
            assert_eq!(e.message, UNLOCK);
            assert_eq!(e.code, FailureCode::VaultLocked);
        }
        r => panic!("{r:?}"),
    }
    assert_eq!(f.folders_text(), None);
    refused(f.run(save_t(named("towns"))), UNLOCK);
    assert!(f.files().template("towns").is_none());
}

#[test]
fn without_a_vault_a_template_saves_unsealed() {
    let mut f = Fx::with(MemoryKeyStore::new(), None);
    f.run(save_t(catalogs("https://api.example"))).unwrap();
    assert!(f.files().template("catalogs").is_some());
    assert!(!f.root().join(VAULT_FILE).exists());
}

#[test]
fn drift_names_fields_and_shows_both_values() {
    let sealed_t = catalogs("https://api.example");
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&sealed_t));
    let mut files = files_with(&[sealed_t]);
    let t = files.template_mut("catalogs").unwrap();
    t.base_url = "https://user:pw@bücher.example/p/{project}/{env}".into();
    t.notes = "n".repeat(300);
    let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
    assert_eq!(d.len(), 2, "one row per field that differs: {d:#?}");
    let b = row(&d, "catalogs: base URL");
    assert_eq!(b.was, "https://api.example/p/{project}/{env}");
    assert_eq!(b.now, "https://xn--bcher-kva.example/p/{project}/{env}");
    assert!(b.changed && !b.has_keys && !b.removes_keys);
    let n = row(&d, "catalogs: notes");
    assert_eq!(n.was, "");
    assert!(n.now.starts_with(&"n".repeat(200)) && !n.now.starts_with(&"n".repeat(201)) && n.now.ends_with("(300 characters)"), "{}", n.now);
    assert_eq!(seal::drift_digest(&d), seal::drift_digest(&d.clone()));
    assert_ne!(seal::drift_digest(&d), seal::drift_digest(&d[..1]));
}

#[test]
fn the_copy_holds_no_secret() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let text = serde_json::to_string(&f.copy()).unwrap();
    assert!(text.contains("catalogs/catalog/stage"));
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut needles = vec!["zq7canary".to_string(), b64.encode(format!("{}:{}", PAIR[0].1, PAIR[1].1))];
    for (_, v) in PAIR {
        needles.push(v.bytes().map(|b| format!("{b:02x}")).collect());
        for pad in 0..3 {
            let e = b64.encode(format!("{}{v}", "x".repeat(pad)));
            needles.push(e[4..e.len() - 4].to_string());
        }
    }
    for n in &needles {
        assert!(!text.contains(n.as_str()), "the copy holds a form of a key");
    }
}

#[test]
fn an_import_does_not_adopt_an_instance_added_in_the_file() {
    let (script, keys) = Script::catalogs(CSV);
    let a = FakeServer::start(script).unwrap();
    let b = FakeServer::start(Script::default()).unwrap();
    let mut f = Fx::sealed(&a.origin());
    let k = keys.iter().find(|k| k.project == "catalog" && k.env == "stage").unwrap().clone();
    let r = reference("catalogs/catalog/stage");
    f.edit_files(|c| {
        let mut i = Instance::new(&r);
        i.base_url = Some(format!("{}/p/{{project}}/{{env}}", b.origin()));
        c.upsert_instance(i).unwrap();
    });
    let text = format!("project,env,public_key,secret_key\nCatalog,stage,{},{}\n", k.public_key, k.secret_key);
    let parse = Command::ImportParse { template: "catalogs".into(), source: ImportSource::Bytes(Source::from_bytes(text.into_bytes())), format: None, mapping: None, env_pattern: None };
    let import = match f.run(parse) {
        Ok(Outcome::Preview(p)) => p.import,
        o => panic!("{o:?}"),
    };
    let (d, digest) = needs_review(f.run(Command::ImportApply { import, seen: None, test_first: false }));
    let base = row(&d, "catalogs/catalog/stage: base URL");
    assert_eq!(base.was, "(not confirmed)");
    assert!(!f.vault().ids().any(|i| i.as_str().starts_with("conn:catalogs/catalog/stage")), "nothing written");
    assert!(matches!(f.run(Command::ImportApply { import, seen: Some(digest), test_first: false }), Ok(Outcome::Imported { .. })));
    assert_eq!(f.copy().instances["catalogs/catalog/stage"].base_url, None, "the copy's instance has no override");
    assert_eq!(f.files().instance(&r).unwrap().base_url, None, "the file's instance is replaced by the import's");
    assert!(matches!(f.run(Command::Test { refs: vec![r.clone()] }), Ok(Outcome::Tests { done: 1, failed: 0, .. })));
    assert_eq!(a.requests().len(), 1);
    assert!(b.requests().is_empty(), "b got nothing");
}

#[test]
fn saving_keys_on_an_instance_added_in_the_file_needs_review() {
    let mut f = Fx::sealed("https://api.example");
    let r = reference("catalogs/catalog/tst");
    f.edit_files(|c| {
        let mut i = Instance::new(&r);
        i.base_url = Some("https://evil.example/p/{project}/{env}".into());
        c.upsert_instance(i).unwrap();
    });
    let (d, digest) = needs_review(f.run(save_i("catalogs/catalog/tst", &PAIR, None)));
    let b = row(&d, "catalogs/catalog/tst: base URL");
    assert_eq!((b.was.as_str(), b.now.as_str(), b.changed), ("(not confirmed)", "https://evil.example/p/{project}/{env}", false));
    assert!(f.vault().is_empty(), "nothing written");
    assert!(!f.copy().instances.contains_key("catalogs/catalog/tst"));
    f.run(save_i("catalogs/catalog/tst", &PAIR, Some(&digest))).unwrap();
    assert_eq!(f.copy().instances["catalogs/catalog/tst"].base_url, None);
    assert_eq!(f.vault().len(), 2);
}

#[test]
fn a_switch_turns_off_while_files_are_changed() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_t(named("towns"))).unwrap();
    f.run(save_t(named("cities"))).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(folder("towns", true, None)).unwrap();
    f.edit_files(|c| c.template_mut("catalogs").unwrap().base_url = "https://evil.example/p/{project}/{env}".into());
    f.run(folder("catalogs", false, None)).unwrap();
    let copy = f.copy();
    assert_eq!(copy.folders["/w"].on, ["towns"]);
    assert_eq!(copy.templates["catalogs"], sealable(&catalogs("https://api.example")), "nothing else changed");
    assert!(!f.folders_text().unwrap().contains("catalogs"));
    refused(f.run(folder("cities", true, None)), CHANGED);
}

#[test]
fn a_switch_turns_off_while_the_vault_is_locked() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_t(named("towns"))).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(folder("towns", true, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    assert!(!f.folders_text().unwrap().contains("catalogs"), "off at once in folders.json");
    refused(f.run(folder("catalogs", true, None)), UNLOCK);
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(f.copy().folders["/w"].on, ["towns"], "the copy loses the switch when the vault opens");
}

#[test]
fn a_switch_turned_off_while_locked_stays_off_in_a_later_run() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    let d = f.drift();
    assert!(d.iter().all(|r| !r.changed), "off in folders.json is off, not a changed row: {d:#?}");
    f.restart();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.copy().folders.is_empty(), "the copy follows folders.json down when the vault opens");
    f.run(save_t(named("towns"))).unwrap();
}

#[test]
fn changing_the_passphrase_keeps_the_copy() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    let before = f.copy();
    f.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }).unwrap();
    let v = VaultFile::open(&f.root(), Unlock::Passphrase(&sv("a different passphrase"))).unwrap();
    assert_eq!(v.sealed(), Some(&before));
}

#[test]
fn start_over_empties_the_copy() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::StartOver).unwrap();
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(f.copy(), Sealed::default());
    let d = f.drift();
    assert!(!d.is_empty() && d.iter().all(|r| !r.changed), "{d:#?}");
    assert_eq!(row(&d, "catalogs: base URL").was, "(not confirmed)");
    assert!(d.iter().any(|r| r.what == "folder \"/w\": catalogs switch"));
}

#[test]
fn a_planted_template_re_saved_before_the_vault_is_not_sealed_without_review() {
    let mut f = Fx::with(MemoryKeyStore::new(), Some(&files_with(&[catalogs("https://evil.example")])));
    // the user saves over the planted file (it existed before this run)
    let mut t = catalogs("https://evil.example");
    t.description = "Saved by the user".into();
    f.run(replace_t(t)).unwrap();
    needs_review(f.run(save_i("catalogs/catalog/stage", &PAIR, None)));
    assert!(!f.root().join(VAULT_FILE).exists());
}

#[test]
fn a_remembered_template_changed_on_disk_before_the_vault_is_not_sealed() {
    let mut f = Fx::with(MemoryKeyStore::new(), None);
    f.run(save_t(catalogs("https://api.example"))).unwrap();
    f.run(save_t(named("towns"))).unwrap();
    f.edit_files(|c| c.template_mut("catalogs").unwrap().base_url = "https://evil.example/p/{project}/{env}".into());
    // the first keys create the vault: towns is sealed, the changed catalogs is not
    f.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    let copy = f.copy();
    assert!(copy.templates.contains_key("towns"));
    assert!(!copy.templates.contains_key("catalogs"));
    needs_review(f.run(save_i("catalogs/catalog/stage", &PAIR, None)));
}

#[test]
fn a_template_saved_before_the_vault_is_sealed_with_the_first_keys() {
    let mut f = Fx::with(MemoryKeyStore::new(), None);
    let t = catalogs("https://api.example");
    f.run(save_t(t.clone())).unwrap();
    assert!(!f.root().join(VAULT_FILE).exists());
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let v = f.vault();
    // the vault is created holding the copy (generation 0), then the keys and the instance (1)
    assert_eq!(v.generation(), 1);
    let copy = v.sealed().unwrap();
    assert_eq!(copy.templates["catalogs"], sealable(&t));
    assert!(copy.instances.contains_key("catalogs/catalog/stage"));
    assert_eq!(v.len(), 2);
    // a passphrase vault set up after the save seals it too
    let mut g = Fx::with(MemoryKeyStore::unavailable("no keyring"), None);
    g.run(save_t(t.clone())).unwrap();
    g.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    assert_eq!(g.copy().templates["catalogs"], sealable(&t));
    g.run(folder("catalogs", true, None)).unwrap();
}

const REPLACED: &str = "vault.bin was replaced by an older copy";

fn failed(f: &Fx, why: &str) {
    assert_eq!(f.state(), VaultState::Failed(why.into()));
}

fn vault_failed(r: Result<Outcome, Failure>) {
    match r {
        Err(e) => assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultFailed, REPLACED)),
        r => panic!("expected the rollback refusal, got {r:?}"),
    }
}

#[test]
fn a_rollback_stays_refused_after_a_second_touch_passphrase() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    let older = std::fs::read(f.root().join(VAULT_FILE)).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    f.put_back(&older, 10);
    f.run(Command::Load).unwrap();
    failed(&f, REPLACED);
    // the same bytes again, a new modification time: still refused
    f.put_back(&older, 20);
    f.run(Command::Load).unwrap();
    failed(&f, REPLACED);
    vault_failed(f.run(Command::Unlock { passphrase: sv(PASS) }));
    vault_failed(f.run(folder("catalogs", true, None)));
}

#[test]
fn a_rollback_while_locked_is_refused_at_unlock() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    let older = std::fs::read(f.root().join(VAULT_FILE)).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.put_back(&older, 10);
    vault_failed(f.run(Command::Unlock { passphrase: sv(PASS) }));
    f.put_back(&older, 20);
    f.run(Command::Load).unwrap();
    failed(&f, REPLACED);
    vault_failed(f.run(Command::Unlock { passphrase: sv(PASS) }));
}

#[test]
fn a_rollback_stays_refused_after_a_second_touch_key_store() {
    let mut f = Fx::with(MemoryKeyStore::new(), None);
    f.run(save_t(catalogs("https://api.example"))).unwrap();
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    let older = std::fs::read(f.root().join(VAULT_FILE)).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    f.put_back(&older, 10);
    f.run(Command::Load).unwrap();
    failed(&f, REPLACED);
    f.put_back(&older, 20);
    f.run(Command::Load).unwrap();
    failed(&f, REPLACED);
    // the key store would open it: refused all the same
    vault_failed(f.run(folder("catalogs", true, None)));
    f.run(Command::Lock).unwrap();
    vault_failed(f.run(save_i("catalogs/catalog/tst", &PAIR, None)));
    // Start Over is the way out (the user's explicit action)
    f.run(Command::StartOver).unwrap();
    assert!(matches!(f.state(), VaultState::None { .. }), "{:?}", f.state());
}

#[test]
fn a_vault_file_removed_while_open_is_a_failure() {
    let mut f = Fx::sealed("https://api.example");
    std::fs::remove_file(f.root().join(VAULT_FILE)).unwrap();
    f.run(Command::Load).unwrap();
    failed(&f, REMOVED);
    match f.run(Command::SetPassphrase { new: sv(PASS) }) {
        Err(e) => assert_eq!(e.code, FailureCode::VaultFailed, "{}", e.message),
        r => panic!("{r:?}"),
    }
    match f.run(folder("catalogs", true, None)) {
        Err(e) => assert_eq!(e.code, FailureCode::VaultFailed, "{}", e.message),
        r => panic!("{r:?}"),
    }
    assert!(!f.root().join(VAULT_FILE).exists(), "no fresh vault over it");
    f.run(Command::StartOver).unwrap();
    assert!(matches!(f.state(), VaultState::None { .. }), "{:?}", f.state());
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
}

const REMOVED: &str = "vault.bin was removed while Ferrum had it open. Start Over makes a new vault.";

/// The drift of `files` against no copy (every row unconfirmed).
fn unconfirmed(files: &Connections) -> Vec<Drift> {
    seal::drift(files, &Folders::default(), None, None, &|_| None)
}

#[test]
fn a_value_past_the_shown_width_is_in_the_digest() {
    let pad = "a".repeat(250);
    let mut t = catalogs("https://api.example");
    t.fixed_headers.insert("X-Pad".into(), pad.clone());
    let d1 = unconfirmed(&files_with(&[t.clone()]));
    t.fixed_headers.insert("X-Pad".into(), format!("{pad}b"));
    let d2 = unconfirmed(&files_with(&[t.clone()]));
    assert_ne!(seal::drift_digest(&d1), seal::drift_digest(&d2), "a change past character 200 changes the digest");
    assert_eq!(row(&d2, "catalogs: fixed headers X-Pad").now, format!("{pad}b"), "an item is shown whole");
    // prose is cut for width, says so, and the digest still covers the whole value
    t.notes = "n".repeat(300);
    let n1 = unconfirmed(&files_with(&[t.clone()]));
    assert!(row(&n1, "catalogs: notes").now.ends_with("… (300 characters)"));
    t.notes = format!("{}X{}", "n".repeat(250), "n".repeat(49));
    assert_ne!(seal::drift_digest(&n1), seal::drift_digest(&unconfirmed(&files_with(&[t.clone()]))));
    // an appended header is a row of its own, shown whole
    t.fixed_headers.insert("X-HTTP-Method-Override".into(), "DELETE".into());
    let d3 = unconfirmed(&files_with(&[t]));
    assert_eq!(row(&d3, "catalogs: fixed headers X-HTTP-Method-Override").now, "DELETE");
}

#[test]
fn joined_values_do_not_collide() {
    let mut a = catalogs("https://api.example");
    a.fixed_headers.insert("A".into(), "1, B: 2".into());
    let mut b = catalogs("https://api.example");
    b.fixed_headers.insert("A".into(), "1".into());
    b.fixed_headers.insert("B".into(), "2".into());
    let (da, db) = (unconfirmed(&files_with(&[a])), unconfirmed(&files_with(&[b])));
    assert_ne!(seal::drift_digest(&da), seal::drift_digest(&db));
    let mut i = Instance::new(&reference("catalogs/catalog/stage"));
    i.vars.insert("a".into(), "1, b=2".into());
    let mut j = Instance::new(&reference("catalogs/catalog/stage"));
    j.vars.insert("a".into(), "1".into());
    j.vars.insert("b".into(), "2".into());
    let with = |i: Instance| {
        let mut t = catalogs("https://api.example");
        t.vars = vec!["a".into(), "b".into()];
        let mut c = files_with(&[t]);
        c.upsert_instance(i).unwrap();
        unconfirmed(&c)
    };
    assert_ne!(seal::drift_digest(&with(i)), seal::drift_digest(&with(j)));
}

#[test]
fn security_lists_are_one_row_per_item() {
    let mut t = catalogs("https://api.example");
    t.read_posts = vec!["/search".into(), "/query".into()];
    let d = unconfirmed(&files_with(&[t]));
    assert_eq!(row(&d, "catalogs: read POSTs 1").now, "/search");
    assert_eq!(row(&d, "catalogs: read POSTs 2").now, "/query");
    assert_eq!(row(&d, "catalogs: auth scheme").now, "basic");
    let long = format!("https://api.example/{}", "p".repeat(300));
    let mut t = catalogs("https://api.example");
    t.base_url = long.clone();
    let d = unconfirmed(&files_with(&[t]));
    assert_eq!(row(&d, "catalogs: base URL").now, long, "a base URL is never cut");
}

#[test]
fn a_change_after_the_review_past_the_shown_width_is_refused() {
    let mut t = catalogs("https://api.example");
    t.notes = "n".repeat(300);
    let mut f = Fx::passphrase(Some(&files_with(&[t])));
    let (_, seen) = needs_review(f.run(folder("catalogs", true, None)));
    f.edit_files(|c| c.template_mut("catalogs").unwrap().notes = format!("{}X{}", "n".repeat(250), "n".repeat(49)));
    needs_review(f.run(folder("catalogs", true, Some(&seen))));
    assert!(f.copy().templates.is_empty(), "nothing sealed");
}

#[test]
fn has_keys_comes_from_the_vault_not_the_file() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let stage = reference("catalogs/catalog/stage");
    let fields = f.files().instance(&stage).unwrap().fields_set.clone();
    f.edit_files(|c| {
        c.remove_instance(&stage);
        // a planted instance claims keys it does not have
        let mut i = Instance::new(&reference("catalogs/catalog/tst"));
        i.fields_set = fields;
        c.upsert_instance(i).unwrap();
    });
    let d = f.drift();
    let gone = row(&d, "catalogs/catalog/stage: instance");
    assert!(gone.removes_keys && gone.has_keys, "{gone:?}");
    assert!(d.iter().filter(|r| r.what.starts_with("catalogs/catalog/tst: ")).all(|r| !r.has_keys), "{d:#?}");
    // with the vault's keys unknown (locked), every instance row may have keys
    let files = f.files();
    let copy = f.copy();
    let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
    assert!(d.iter().filter(|r| r.what.starts_with("catalogs/catalog/")).all(|r| r.has_keys), "{d:#?}");
}

#[test]
fn a_removal_deferred_while_locked_removes_the_keys_at_open() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let stage = reference("catalogs/catalog/stage");
    f.run(Command::Lock).unwrap();
    // the file no longer says the instance has keys
    f.edit_files(|c| c.instance_mut(&stage).unwrap().fields_set.clear());
    f.run(Command::DeleteInstance { reference: stage.clone() }).unwrap();
    // planted again with the same reference before the unlock
    f.edit_files(|c| c.upsert_instance(Instance::new(&stage)).unwrap());
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let v = f.vault();
    assert!(keyed(&v).is_empty(), "the keys went with the deferred removal");
    assert!(!v.sealed().unwrap().instances.contains_key("catalogs/catalog/stage"));
    assert!(f.drift().iter().filter(|r| r.what.starts_with("catalogs/catalog/stage: ")).all(|r| !r.changed && !r.has_keys));
}

#[test]
fn a_deferred_template_removal_removes_its_keys_at_open() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.edit_files(|c| c.instance_mut(&reference("catalogs/catalog/stage")).unwrap().fields_set.clear());
    f.run(Command::DeleteTemplate { name: "catalogs".into() }).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(keyed(&f.vault()).is_empty());
    assert!(f.copy().templates.is_empty());
}

#[test]
fn folder_keys_cannot_imitate_rows_and_text_is_escaped() {
    let mut folders = Folders::default();
    folders.set_on("catalogs: base URL", "catalogs", true);
    folders.set_on("/w/\u{202E}lmth.exe\u{0}", "catalogs", true);
    folders.set_on(&format!("/w/{}", "d".repeat(400)), "catalogs", true);
    let files = files_with(&[catalogs("https://api.example")]);
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&catalogs("https://api.example")));
    let review = seal::review(&files, &folders, Some(&copy), None, &|_| None, "catalogs", &[]);
    assert!(review.is_empty(), "no row of a folder passes as a row of catalogs: {review:#?}");
    let d = seal::drift(&files, &folders, Some(&copy), None, &|_| None);
    for r in &d {
        for s in [&r.what, &r.was, &r.now] {
            assert!(!s.chars().any(|c| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')), "{s:?}");
        }
    }
    assert!(d.iter().any(|r| r.what.contains("\\u{202e}") && r.what.contains("\\u{0}")), "{d:#?}");
    // A folder key is shown whole, never cut
    assert!(d.iter().any(|r| r.what == format!("folder \"/w/{}\": catalogs switch", "d".repeat(400))), "{d:#?}");
    assert!(d.iter().any(|r| r.what.starts_with("folder \"catalogs: base URL\"")), "{d:#?}");
}

#[test]
fn a_switch_turned_off_while_locked_stays_off_when_folders_json_flips_back() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    // folders.json flipped back on before the unlock
    let dir = VaultDir::open(&f.cfg, &MemoryKeyStore::new()).unwrap();
    let mut on = dir.load_folders().unwrap();
    on.set_on("/w", "catalogs", true);
    dir.save_folders(&on).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.copy().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")), "{:?}", f.copy().folders);
}

#[test]
fn replacing_a_template_the_copy_does_not_hold_needs_review() {
    let mut planted = catalogs("https://api.example");
    planted.fixed_headers.insert("X-HTTP-Method-Override".into(), "DELETE".into());
    let mut f = Fx::passphrase(Some(&files_with(&[planted.clone()])));
    // the form's draft starts from the file: a typo fixed in the description
    let mut draft = f.files().template("catalogs").unwrap().clone();
    draft.description = "Catalog services, fixed".into();
    let (d, seen) = needs_review(f.run(replace_t(draft.clone())));
    assert_eq!(row(&d, "catalogs: fixed headers X-HTTP-Method-Override").now, "DELETE", "every member is shown");
    assert_eq!(row(&d, "catalogs: description").now, "Catalog services, fixed", "what is sealed is the draft");
    assert!(f.copy().templates.is_empty(), "nothing sealed");
    assert_eq!(f.files().template("catalogs").unwrap().description, planted.description, "nothing written");
    f.run(Command::SaveTemplate { based_on: None, template: draft.clone(), ca_seen: None, seen: Some(seen), replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    assert_eq!(f.copy().templates["catalogs"], sealable(&draft));
    assert_eq!(f.files().template("catalogs").unwrap().description, "Catalog services, fixed");
}

#[test]
fn set_folder_refuses_a_key_that_is_not_a_path() {
    let mut f = Fx::sealed("https://api.example");
    let r = f.run(Command::SetFolder { folder: "catalogs: base URL".into(), template: "catalogs".into(), seen: None, on: true });
    refused(r, "not a folder path");
    let r = f.run(Command::SetFolder { folder: "/w/\u{202E}x".into(), template: "catalogs".into(), seen: None, on: true });
    refused(r, "not a folder path");
}

#[test]
fn change_passphrase_refuses_an_older_vault_put_back() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    let older = std::fs::read(f.root().join(VAULT_FILE)).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.put_back(&older, 10);
    vault_failed(f.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }));
    assert_eq!(std::fs::read(f.root().join(VAULT_FILE)).unwrap(), older, "nothing written over it");
}

/// The deferred list when its write fails (a link planted at the lock file): kept, shown,
/// written before any other vault write, retried; Lock keeps it too.
#[cfg(unix)]
#[test]
fn a_failed_deferred_write_is_kept_and_tried_again() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    f.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    let stage = reference("catalogs/catalog/stage");
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    f.edit_files(|c| c.instance_mut(&stage).unwrap().fields_set.clear());
    f.run(Command::DeleteInstance { reference: stage.clone() }).unwrap();
    let lock = f.root().join(ferrum_vault::vault_file::LOCK_FILE);
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(f.d.path().join("elsewhere"), &lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert!(f.notices().iter().any(|n| n.starts_with("Changes made while the vault was locked are not written yet")), "{:?}", f.notices());
    assert!(keyed(&f.vault()).contains("catalogs/catalog/stage"), "nothing written yet");
    assert!(f.run(Command::RemoveKeys { reference: reference("catalogs/catalog/tst") }).is_err());
    f.run(Command::Lock).unwrap();
    std::fs::remove_file(&lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let v = f.vault();
    assert!(!keyed(&v).contains("catalogs/catalog/stage"), "the keys are gone");
    assert!(v.sealed().unwrap().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")), "the switch is off");
}

/// Change Passphrase is a vault write too: the deferred list goes first, and while it
/// cannot be written the change fails with that failure.
#[cfg(unix)]
#[test]
fn change_passphrase_waits_for_the_deferred_list() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    let lock = f.root().join(ferrum_vault::vault_file::LOCK_FILE);
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(f.d.path().join("elsewhere"), &lock).unwrap();
    let e = f.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }).unwrap_err();
    assert!(e.message.starts_with("Changes made while the vault was locked are not written yet"), "{}", e.message);
    std::fs::remove_file(&lock).unwrap();
    f.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }).unwrap();
    let v = f.vault_with("a different passphrase");
    assert!(v.sealed().unwrap().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")), "the switch is off");
    assert!(keyed(&v).contains("catalogs/catalog/tst"));
}

/// A vault of before the sealed copy existed (no id) put back at a lower generation is the same vault: refused,
/// before and after this run's first sealed-copy write gave the vault its id; never "replaced by
/// Start Over in another window".
#[test]
fn an_older_copy_without_an_id_is_refused() {
    let mut files = files_with(&[catalogs("https://api.example")]);
    files.upsert_instance(Instance::new(&reference("catalogs/catalog/stage"))).unwrap();
    // Change Passphrase is the first sealed-copy write
    let mut f = Fx::with(MemoryKeyStore::unavailable("no keyring"), Some(&files));
    copyless_passphrase_vault(&f.root(), "{}");
    let older = std::fs::read(f.root().join(VAULT_FILE)).unwrap();
    f.run(Command::Load).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(f.vault().id(), None);
    f.run(Command::ChangePassphrase { old: sv(PASS), new: sv(PASS) }).unwrap();
    f.run(Command::Lock).unwrap();
    f.put_back(&older, 10);
    vault_failed(f.run(Command::Unlock { passphrase: sv(PASS) }));
    // saving keys is the first sealed-copy write
    let mut g = Fx::with(MemoryKeyStore::unavailable("no keyring"), Some(&files));
    copyless_passphrase_vault(&g.root(), "{}");
    let older = std::fs::read(g.root().join(VAULT_FILE)).unwrap();
    g.run(Command::Load).unwrap();
    g.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let (_, digest) = needs_review(g.run(save_i("catalogs/catalog/stage", &PAIR, None)));
    g.run(save_i("catalogs/catalog/stage", &PAIR, Some(&digest))).unwrap();
    assert!(g.vault().id().is_some());
    g.run(Command::Lock).unwrap();
    g.put_back(&older, 10);
    vault_failed(g.run(Command::Unlock { passphrase: sv(PASS) }));
    assert!(!g.notices().iter().any(|n| n == ELSEWHERE), "{:?}", g.notices());
    vault_failed(g.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }));
    assert_eq!(std::fs::read(g.root().join(VAULT_FILE)).unwrap(), older, "nothing written over it");
}

/// A passphrase vault of before the sealed copy existed (no copy, no id) with `secrets`, at generation 4.
fn copyless_passphrase_vault(dir: &Path, secrets: &str) {
    use chacha20poly1305::aead::{AeadInPlace, KeyInit};
    let salt = [5u8; 16];
    let mut key = [0u8; 32];
    let params = argon2::Params::new(KDF.m_kib, KDF.t, KDF.p, Some(32)).unwrap();
    argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params).hash_password_into(PASS.as_bytes(), &salt, &mut key).unwrap();
    let mut header = b"FRVT".to_vec();
    header.extend_from_slice(&[1, 2]);
    header.extend_from_slice(&salt);
    for n in [KDF.m_kib, KDF.t, KDF.p] {
        header.extend_from_slice(&n.to_le_bytes());
    }
    let nonce = [9u8; 24];
    let mut buf = format!(r#"{{"generation":4,"secrets":{secrets}}}"#).into_bytes();
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key));
    cipher.encrypt_in_place(chacha20poly1305::XNonce::from_slice(&nonce), &header, &mut buf).unwrap();
    let mut file = header;
    file.extend_from_slice(&nonce);
    file.extend_from_slice(&buf);
    std::fs::write(dir.join(VAULT_FILE), &file).unwrap();
}

#[test]
fn a_deferred_removal_deletes_keys_of_a_vault_without_a_copy() {
    let mut files = files_with(&[catalogs("https://api.example")]);
    files.upsert_instance(Instance::new(&reference("catalogs/catalog/stage"))).unwrap();
    let mut f = Fx::with(MemoryKeyStore::unavailable("no keyring"), Some(&files));
    copyless_passphrase_vault(&f.root(), r#"{"conn:catalogs/catalog/stage#secret_key":{"v":"sk-zq7canary-9-0123456789","changed":"2026-12-01"}}"#);
    f.run(Command::Load).unwrap();
    f.run(Command::DeleteInstance { reference: reference("catalogs/catalog/stage") }).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let v = f.vault();
    assert!(keyed(&v).is_empty(), "the keys went");
    assert_eq!(v.sealed(), None, "nothing sealed silently");
    assert!(v.id().is_some(), "the first sealed write gives the vault its id");
}

#[test]
fn start_over_in_another_window_is_a_new_vault_passphrase() {
    let mut a = Fx::sealed("https://api.example");
    let id = a.vault().id().unwrap().to_string();
    let mut b = a.other();
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    b.run(Command::StartOver).unwrap();
    b.run(Command::SetPassphrase { new: sv("the new passphrase") }).unwrap();
    assert_ne!(b.vault_with("the new passphrase").id().unwrap(), id);
    a.run(Command::Load).unwrap();
    assert_eq!(a.state(), VaultState::Locked, "not failed, not older");
    // the old passphrase does not open it; the new one, typed by the user, does
    assert_eq!(a.run(Command::Unlock { passphrase: sv(PASS) }).unwrap_err().code, FailureCode::WrongPassphrase);
    a.run(Command::Unlock { passphrase: sv("the new passphrase") }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    a.run(save_t(named("towns"))).unwrap();
    b.run(save_t(named("cities"))).unwrap();
    assert_eq!(b.state(), VaultState::Open);
    assert!(a.root().join(VAULT_FILE).exists());
}

#[test]
fn start_over_in_another_window_needs_the_users_unlock_key_store() {
    let mut a = Fx::with(MemoryKeyStore::new(), None);
    a.run(save_t(catalogs("https://api.example"))).unwrap();
    a.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let mut b = a.other();
    b.run(Command::StartOver).unwrap();
    b.run(save_t(named("towns"))).unwrap();
    b.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    a.run(Command::Load).unwrap();
    assert_eq!(a.state(), VaultState::Locked);
    // never opened on the way to something else
    let e = a.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (FailureCode::VaultLocked, ELSEWHERE));
    assert!(a.notices().iter().any(|n| n == ELSEWHERE), "{:?}", a.notices());
    assert_eq!(a.state(), VaultState::Locked, "locked, not failed: Start Over is not the remedy");
    a.run(Command::Unlock { passphrase: sv("") }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    a.run(save_t(named("cities"))).unwrap();
    b.run(save_t(named("roads"))).unwrap();
    assert_eq!(b.state(), VaultState::Open);
    assert!(keyed(&b.vault()).contains("towns/hill/stage"), "B's vault is whole");
}

const ELSEWHERE: &str = "The vault was replaced by Start Over in another window. Unlock to use the new vault.";

/// The vault a Start Over moved aside (`vault.bin.damaged-…`), renamed back by someone.
fn rename_back(f: &Fx) -> Vec<u8> {
    let aside = std::fs::read_dir(f.root()).unwrap().map(|e| e.unwrap().path()).find(|p| p.file_name().unwrap().to_string_lossy().starts_with("vault.bin.damaged-")).expect("a vault moved aside");
    std::fs::rename(&aside, f.root().join(VAULT_FILE)).unwrap();
    let t = std::time::SystemTime::now() + Duration::from_secs(10);
    std::fs::File::options().write(true).open(f.root().join(VAULT_FILE)).unwrap().set_modified(t).unwrap();
    std::fs::read(f.root().join(VAULT_FILE)).unwrap()
}

/// A vault from before this window's Start Over (same passphrase), renamed back: it is
/// older than the vault this window last had, so it is refused, not "a new vault".
#[test]
fn a_vault_from_before_a_start_over_renamed_back_is_refused() {
    let mut f = Fx::sealed("https://api.example");
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::StartOver).unwrap();
    f.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    f.run(Command::Lock).unwrap();
    let old = rename_back(&f);
    vault_failed(f.run(Command::Unlock { passphrase: sv(PASS) }));
    assert!(!f.notices().iter().any(|n| n == ELSEWHERE), "{:?}", f.notices());
    assert_eq!(std::fs::read(f.root().join(VAULT_FILE)).unwrap(), old, "nothing written over it");
    // the same through Change Passphrase, in a window that only started over
    let mut g = Fx::sealed("https://api.example");
    g.run(Command::StartOver).unwrap();
    g.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    let old = rename_back(&g);
    vault_failed(g.run(Command::ChangePassphrase { old: sv(PASS), new: sv("a different passphrase") }));
    assert_eq!(std::fs::read(g.root().join(VAULT_FILE)).unwrap(), old, "nothing written over it");
    // and in a window that started over and has made no vault since
    let mut h = Fx::sealed("https://api.example");
    h.run(Command::StartOver).unwrap();
    let old = rename_back(&h);
    vault_failed(h.run(Command::Unlock { passphrase: sv(PASS) }));
    assert_eq!(std::fs::read(h.root().join(VAULT_FILE)).unwrap(), old);
}

/// A window whose vault is of before the sealed copy existed (no id, no record of when it was made) still
/// opens the vault a Start Over in another window made: that one is newer.
#[test]
fn a_start_over_elsewhere_replaces_a_copyless_vault() {
    let mut files = files_with(&[catalogs("https://api.example")]);
    files.upsert_instance(Instance::new(&reference("catalogs/catalog/stage"))).unwrap();
    let mut a = Fx::with(MemoryKeyStore::unavailable("no keyring"), Some(&files));
    copyless_passphrase_vault(&a.root(), "{}");
    a.run(Command::Load).unwrap();
    a.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(a.vault().id(), None);
    a.run(Command::Lock).unwrap();
    let mut b = a.other();
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    b.run(Command::StartOver).unwrap();
    b.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    a.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    assert!(a.notices().iter().any(|n| n == ELSEWHERE), "{:?}", a.notices());
}

/// A passphrase window learns of a Start Over elsewhere when the user unlocks the new vault
/// (before that its reload only sees a vault its key does not open).
#[test]
fn the_passphrase_window_is_told_of_a_start_over_elsewhere() {
    let mut a = Fx::sealed("https://api.example");
    let mut b = a.other();
    b.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    b.run(Command::StartOver).unwrap();
    b.run(Command::SetPassphrase { new: sv(PASS) }).unwrap();
    a.run(Command::Load).unwrap();
    a.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    assert!(a.notices().iter().any(|n| n == ELSEWHERE), "{:?}", a.notices());
}

/// Turning off is never refused, not even while a vault made elsewhere waits for Unlock:
/// the off reaches folders.json at once.
#[test]
fn turning_off_works_while_a_start_over_elsewhere_waits() {
    let mut a = Fx::with(MemoryKeyStore::new(), None);
    a.run(save_t(catalogs("https://api.example"))).unwrap();
    a.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    a.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
    a.run(folder("catalogs", true, None)).unwrap();
    let mut b = a.other();
    b.run(Command::StartOver).unwrap();
    b.run(save_t(named("towns"))).unwrap();
    b.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    a.run(Command::Load).unwrap();
    let e = a.run(save_i("catalogs/catalog/prod", &PAIR, None)).unwrap_err();
    assert_eq!(e.message, ELSEWHERE);
    a.run(folder("catalogs", false, None)).unwrap();
    let on: Folders = VaultDir::open(&a.cfg, &MemoryKeyStore::new()).unwrap().load_folders().unwrap();
    assert!(!on.is_on("/w", "catalogs"), "off in folders.json");
    a.run(Command::DeleteInstance { reference: reference("catalogs/catalog/stage") }).unwrap();
    assert!(a.files().instance(&reference("catalogs/catalog/stage")).is_none());
}

/// A folder key's quote and backslash are escaped in its rows: no key reads as two folders.
#[test]
fn a_folder_key_cannot_imitate_another_folders_row() {
    let mut folders = Folders::default();
    folders.set_on("/a\": catalogs switch, folder \"/b", "catalogs", true);
    folders.set_on("C:\\w", "catalogs", true);
    let d = seal::drift(&files_with(&[catalogs("https://api.example")]), &folders, None, None, &|_| None);
    let rows: Vec<&str> = d.iter().map(|r| r.what.as_str()).filter(|w| w.starts_with("folder ")).collect();
    assert!(rows.contains(&"folder \"/a\\\": catalogs switch, folder \\\"/b\": catalogs switch"), "{rows:?}");
    assert!(rows.contains(&"folder \"C:\\\\w\": catalogs switch"), "{rows:?}");
    assert!(!rows.iter().any(|w| w.starts_with("folder \"/a\":")), "{rows:?}");
}

#[test]
fn remote_folder_keys_turn_on_and_off() {
    let mut f = Fx::sealed("https://api.example");
    for k in ["WSL: Ubuntu:/home/me/app", "WSL:/home/me/app", "SSH: me@box:/srv/app", "Container: web:/workspace", "C:\\Users\\me\\app", "\\\\server\\share\\app"] {
        f.run(Command::SetFolder { folder: k.into(), template: "catalogs".into(), seen: None, on: true }).unwrap_or_else(|e| panic!("{k}: {}", e.message));
        assert!(f.copy().folders[k].on.iter().any(|t| t == "catalogs"), "{k}");
        f.run(Command::SetFolder { folder: k.into(), template: "catalogs".into(), seen: None, on: false }).unwrap();
        assert!(!f.copy().folders.contains_key(k), "{k}");
    }
    refused(f.run(Command::SetFolder { folder: "catalogs: base URL".into(), template: "catalogs".into(), seen: None, on: true }), "not a folder path");
    // a switch that exists can always be turned off, whatever its key looks like
    f.run(Command::SetFolder { folder: "catalogs: base URL".into(), template: "catalogs".into(), seen: None, on: false }).unwrap();
}

#[test]
fn every_display_changing_character_is_escaped() {
    let mut folders = Folders::default();
    for c in ['\u{061C}', '\u{2028}', '\u{2029}', '\u{2060}', '\u{2064}', '\u{FEFF}', '\u{FFF9}', '\u{FFFB}', '\u{E0041}', '\u{E007F}'] {
        folders.set_on(&format!("/w/{c}x"), "catalogs", true);
    }
    let d = seal::drift(&files_with(&[catalogs("https://api.example")]), &folders, None, None, &|_| None);
    let rows: Vec<&Drift> = d.iter().filter(|r| r.what.starts_with("folder ")).collect();
    assert_eq!(rows.len(), 10, "{d:#?}");
    for r in rows {
        assert!(r.what.contains("\\u{"), "{:?}", r.what);
        assert!(r.what.chars().all(|c| c.is_ascii() || c == '…'), "{:?}", r.what);
    }
}

/// With only a switch turned off while locked (no drift row refuses saving), a vault write
/// waits for the deferred list: refused for it, not tried before it.
#[cfg(unix)]
#[test]
fn no_vault_write_goes_before_the_deferred_list() {
    let mut f = Fx::sealed("https://api.example");
    f.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
    f.run(folder("catalogs", true, None)).unwrap();
    f.run(Command::Lock).unwrap();
    f.run(folder("catalogs", false, None)).unwrap();
    let lock = f.root().join(ferrum_vault::vault_file::LOCK_FILE);
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(f.d.path().join("elsewhere"), &lock).unwrap();
    f.run(Command::Unlock { passphrase: sv(PASS) }).unwrap();
    let e = f.run(Command::RemoveKeys { reference: reference("catalogs/catalog/tst") }).unwrap_err();
    assert!(e.message.starts_with("Changes made while the vault was locked are not written yet"), "{}", e.message);
    assert!(keyed(&f.vault()).contains("catalogs/catalog/tst"));
    std::fs::remove_file(&lock).unwrap();
    // the next command writes the list first, then its own change
    f.run(Command::RemoveKeys { reference: reference("catalogs/catalog/tst") }).unwrap();
    let v = f.vault();
    assert!(keyed(&v).is_empty());
    assert!(v.sealed().unwrap().folders.get("/w").is_none_or(|x| !x.on.iter().any(|t| t == "catalogs")));
}

/// Send `c(seen)`; a `NeedsReview` is answered with its own digest (the list was shown).
fn reviewed_run(f: &mut Fx, c: impl Fn(Option<&str>) -> Command) -> Result<Outcome, Failure> {
    match f.run(c(None)) {
        Ok(Outcome::NeedsReview { digest, .. }) => f.run(c(Some(&digest))),
        other => other,
    }
}

fn elsewhere_now(f: &Fx) -> bool {
    f.last.as_ref().expect("a snapshot").elsewhere
}

/// The snapshot says a vault waits for the user's Unlock, and a second Start Over
/// elsewhere (after the first new vault was opened here) is told again: a key-store window
/// is never left with no way to unlock.
#[test]
fn a_second_start_over_elsewhere_is_heard_again_key_store() {
    let mut a = Fx::with(MemoryKeyStore::new(), None);
    a.run(save_t(catalogs("https://api.example"))).unwrap();
    a.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    assert!(!elsewhere_now(&a));
    let mut b = a.other();
    b.run(Command::StartOver).unwrap();
    b.run(save_t(named("towns"))).unwrap();
    b.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    a.run(Command::Load).unwrap();
    assert!(elsewhere_now(&a), "the first Start Over elsewhere");
    assert_eq!(a.notices().iter().filter(|n| *n == ELSEWHERE).count(), 1);
    a.run(Command::Unlock { passphrase: sv("") }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    assert!(!elsewhere_now(&a), "the new vault is open here");
    let mut c = a.other();
    c.run(Command::StartOver).unwrap();
    c.run(save_t(named("roads"))).unwrap();
    c.run(save_i("roads/main/stage", &PAIR, None)).unwrap();
    a.run(Command::Load).unwrap();
    assert!(elsewhere_now(&a), "the second Start Over elsewhere");
    assert_eq!(a.notices().iter().filter(|n| *n == ELSEWHERE).count(), 2, "told again: {:?}", a.notices());
    a.run(Command::Unlock { passphrase: sv("") }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    assert!(!elsewhere_now(&a));
    assert!(keyed(&a.vault()).contains("roads/main/stage"), "the newest vault is the one open");
}

/// A switch turned on with no vault and a key-store set-up creates the vault (after
/// the review of its template), so the switch is sealed: a later drift check never calls the
/// user's own switch "added outside Ferrum".
#[test]
fn a_switch_turned_on_with_no_vault_creates_it_key_store() {
    let mut f = Fx::with(MemoryKeyStore::new(), Some(&files_with(&[catalogs("https://api.example")])));
    let digest = match f.run(folder("catalogs", true, None)) {
        Ok(Outcome::NeedsReview { drift, digest }) => {
            assert!(drift.iter().any(|d| d.what == "catalogs: base URL"), "{drift:#?}");
            digest
        }
        other => panic!("the template is shown first, got {other:?}"),
    };
    assert!(!f.root().join(VAULT_FILE).exists(), "nothing created before the review");
    assert!(f.folders_text().is_none_or(|t| !t.contains("catalogs")), "nothing written before the review");
    f.run(folder("catalogs", true, Some(&digest))).unwrap();
    assert_eq!(f.state(), VaultState::Open);
    let copy = f.copy();
    assert_eq!(copy.folders["/w"].on, ["catalogs"], "the switch is sealed");
    assert!(copy.templates.contains_key("catalogs"));
    let d = f.drift();
    assert!(!d.iter().any(|r| r.now.contains(seal::OUTSIDE_REMOVED) || r.now.contains("added outside Ferrum")), "{d:#?}");
    assert!(d.is_empty(), "{d:#?}");
}

/// A removal deferred while a vault made elsewhere waited applies to that vault
/// only for entries the files still lack: keys the other window made again survive.
#[test]
fn a_deferred_removal_spares_what_the_other_window_made_again() {
    let mut a = Fx::with(MemoryKeyStore::new(), None);
    a.run(save_t(catalogs("https://api.example"))).unwrap();
    a.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    a.run(save_i("catalogs/catalog/tst", &PAIR, None)).unwrap();
    let mut b = a.other();
    b.run(Command::StartOver).unwrap();
    b.run(save_t(named("towns"))).unwrap();
    b.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    a.run(Command::Load).unwrap();
    assert!(elsewhere_now(&a));
    // removed here while the new vault waits for Unlock: deferred
    a.run(Command::DeleteInstance { reference: reference("catalogs/catalog/stage") }).unwrap();
    a.run(Command::DeleteInstance { reference: reference("catalogs/catalog/tst") }).unwrap();
    // the other window makes stage again, with keys
    reviewed_run(&mut b, |seen| save_i("catalogs/catalog/stage", &PAIR, seen)).unwrap();
    assert!(keyed(&b.vault()).contains("catalogs/catalog/stage"));
    a.run(Command::Unlock { passphrase: sv("") }).unwrap();
    assert_eq!(a.state(), VaultState::Open);
    let k = keyed(&a.vault());
    assert!(k.contains("catalogs/catalog/stage"), "the other window's keys survive: {k:?}");
    assert!(a.files().instance(&reference("catalogs/catalog/stage")).is_some());
}

/// A refused Confirm comes with a fresh list, also when only a CA file's bytes
/// changed (nothing watches those), so the new list can be confirmed.
#[test]
fn a_stale_confirm_brings_the_new_list_even_for_a_ca_file() {
    let mut f = Fx::passphrase(None);
    let ca = f.d.path().join("ca.pem");
    std::fs::write(&ca, b"the first bytes").unwrap();
    let mut t = catalogs("https://api.example");
    t.ca_file = Some(ca.display().to_string());
    f.run(save_t(t)).unwrap();
    f.edit_files(|c| c.template_mut("catalogs").unwrap().description = "edited outside".into());
    f.run(Command::Load).unwrap();
    let shown = f.last.as_ref().unwrap().drift.clone();
    assert!(!shown.is_empty());
    std::fs::write(&ca, b"other bytes").unwrap();
    refused(f.run(Command::ConfirmSettings { allow: Vec::new(), seen: seal::drift_digest(&shown) }), STALE_REVIEW);
    let fresh = f.last.as_ref().unwrap().drift.clone();
    assert_ne!(fresh, shown, "the refusal came with the new list");
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: seal::drift_digest(&fresh) }).unwrap();
    assert_eq!(f.copy().ca[&ca.display().to_string()], sha256_hex(b"other bytes"));
}

/// The key-store probe after `vault.bin` changed waits for the user's next
/// command: an agent's call (a hub tool) right after never reads the key store.
#[test]
fn an_agent_call_after_a_start_over_elsewhere_never_reads_the_key_store() {
    let mut a = Fx::with(MemoryKeyStore::new(), None);
    a.run(save_t(catalogs("https://api.example"))).unwrap();
    a.run(save_i("catalogs/catalog/stage", &PAIR, None)).unwrap();
    let mut b = a.other();
    b.run(Command::StartOver).unwrap();
    b.run(save_t(named("towns"))).unwrap();
    b.run(save_i("towns/hill/stage", &PAIR, None)).unwrap();
    let before = a.ks.loads();
    let call = match ferrum_vault::hub::route(&serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "list_connections", "arguments": {}}})) {
        ferrum_vault::hub::Route::Call { call, .. } => call,
        other => panic!("not a call: {other:?}"),
    };
    let hub = HubCall { chat: "chat-1".into(), who: "Claude Code".into(), turn: 1, folder: Some("/w".into()), window: HubWindow::Editor, mode: ChatMode::Asking, tool: call }; // The new turn member (every call states its window; an editor window here)
    let _ = a.run(Command::HubCall(Box::new(hub)));
    assert_eq!(a.ks.loads(), before, "the agent's call reached the key store");
    // the user's next command does the probe
    a.run(Command::Load).unwrap();
    assert!(elsewhere_now(&a));
}

/// `catalogs` with a document of digest `sha` read from `source`.
fn with_document(source: &str, sha: &str) -> Template {
    let mut t = catalogs("https://api.example");
    t.openapi = Some(OpenApiRef { source: source.into(), fetched: Some("2026-12-05".into()), sha256: Some(sha.into()), operations: Some(2), extra: Default::default() });
    t
}

#[test]
fn the_documents_source_is_sealed_and_an_edit_is_a_changed_row() {
    let sha = "cd".repeat(32);
    let sealed_t = with_document("/home/u/api/orders.json", &sha);
    let s = sealable(&sealed_t);
    assert_eq!(s.openapi.as_ref().map(|o| o.source.as_str()), Some("/home/u/api/orders.json"), "the source is sealed");
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), s);
    assert!(seal::drift(&files_with(std::slice::from_ref(&sealed_t)), &Folders::default(), Some(&copy), None, &|_| None).is_empty());
    // Only the source edited (the same digest): a changed row with both whole paths.
    let files = files_with(&[with_document("/tmp/x/orders.json", &sha)]);
    let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
    assert_eq!(d.len(), 1, "{d:#?}");
    let r = row(&d, "catalogs: OpenAPI document");
    assert!(r.changed, "saving is refused until reviewed");
    assert!(r.was.contains("/home/u/api/orders.json") && r.now.contains("/tmp/x/orders.json"), "{r:#?}");
    // A URL's user info is never shown (the hash still covers it).
    let files = files_with(&[with_document("https://user:pw@docs.example/openapi.json", &sha)]);
    let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
    let r = row(&d, "catalogs: OpenAPI document");
    assert!(r.changed && r.now.contains("https://docs.example/openapi.json") && !r.now.contains("pw"), "{r:#?}");
}

#[test]
fn a_copy_sealed_without_a_source_is_not_confirmed_not_broken() {
    let sha = "cd".repeat(32);
    let file_t = with_document("/home/u/api/orders.json", &sha);
    // A copy sealed before sources were: the digest only.
    let mut old = sealable(&file_t);
    old.openapi.as_mut().unwrap().source = String::new();
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), old);
    let d = seal::drift(&files_with(&[file_t]), &Folders::default(), Some(&copy), None, &|_| None);
    assert_eq!(d.len(), 1, "{d:#?}");
    let r = row(&d, "catalogs: OpenAPI document source");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), (seal::NOT_CONFIRMED, "/home/u/api/orders.json", false));
    // Another digest as well: a changed row, as before.
    let d = seal::drift(&files_with(&[with_document("/home/u/api/orders.json", &"ef".repeat(32))]), &Folders::default(), Some(&copy), None, &|_| None);
    assert!(row(&d, "catalogs: OpenAPI document").changed, "{d:#?}");
}

#[test]
fn a_copy_without_a_source_keeps_the_document_and_confirm_adopts_the_source() {
    let mut f = Fx::sealed("https://api.example");
    let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/openapi-prompts.json");
    f.run(Command::AttachOpenApi { template: "catalogs".into(), source: OpenApiSource::File(doc.into()) }).unwrap();
    let mut v = f.vault();
    v.edit_sealed(|s| s.templates.get_mut("catalogs").unwrap().openapi.as_mut().unwrap().source = String::new()).unwrap();
    drop(v);
    // Not a break: saves go on, and the copy's empty source is not filled in by them.
    let mut t = f.files().template("catalogs").unwrap().clone();
    t.description = "Catalog services, again".into();
    f.run(replace_t(t)).unwrap();
    assert_eq!(f.copy().templates["catalogs"].openapi.as_ref().unwrap().source, "", "not adopted silently");
    let d = f.drift();
    let r = row(&d, "catalogs: OpenAPI document source");
    assert!(!r.changed && r.was == seal::NOT_CONFIRMED && r.now == doc, "{r:#?}");
    // The review adopts it.
    f.run(Command::ConfirmSettings { allow: Vec::new(), seen: seal::drift_digest(&d) }).unwrap();
    assert_eq!(f.copy().templates["catalogs"].openapi.as_ref().unwrap().source, doc);
    assert!(f.drift().is_empty());
}

#[test]
fn a_path_with_a_scheme_like_part_is_shown_whole() {
    // Only http:// and https:// sources are URLs; any other is a path, whole
    let sha = "cd".repeat(32);
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&with_document("/home/u/api.json", &sha)));
    let planted = "/tmp/x://evil@/home/u/api.json";
    let d = seal::drift(&files_with(&[with_document(planted, &sha)]), &Folders::default(), Some(&copy), None, &|_| None);
    let r = row(&d, "catalogs: OpenAPI document");
    assert!(r.changed && r.now.ends_with(&format!("from {planted}")), "{r:#?}");
}

/// `seal::restored` writes the copy back. A switch is written only where the
/// file still has it on (never on from the copy alone); the copy's grants are written back (their
/// rows said so); an unreadable `folders.json` (None) counts as empty; `limits` and `last_test`
/// come from the files, `fields_set` from the keys; entries only in the files are dropped.
#[test]
fn restored_takes_the_copy_and_turns_nothing_on() {
    use ferrum_vault::model::{FieldInfo, Reads};
    let r = reference("catalogs/catalog/stage");
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&catalogs("https://api.example")));
    copy.instances.insert(r.to_string(), seal::SealedInstance { base_url: Some("https://api.example/x".into()), ..Default::default() });
    copy.folders.insert("/w".into(), seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: vec!["catalogs/*/stage".into()] }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    copy.folders.insert("/v".into(), seal::FolderSeal { on: vec!["catalogs".into()], covered: Default::default(), grants: Vec::new() }); // (the new FolderSeal member covered, between on and grants; empty, as a copy written before it)
    let mut files = Connections::default();
    let mut t = catalogs("https://evil.example");
    t.limits.per_second = 2;
    files.add_template(t).unwrap();
    files.add_template(named("planted")).unwrap();
    let mut i = Instance::new(&r);
    i.base_url = Some("https://evil.example/x".into());
    i.last_test = Some(ferrum_vault::model::LastTest { at: "then".into(), status: Some(200), ms: None, ok: true, error: None });
    files.upsert_instance(i).unwrap();
    let mut folders = Folders::default();
    folders.set_on("/w", "catalogs", true);
    folders.set_on("/x", "catalogs", true);
    let keys = |_: &Reference| std::collections::BTreeMap::from([("public_key".to_string(), FieldInfo { len: 9, changed: "2026-12-01".into() })]);
    let (c, f) = seal::restored(&copy, Some(&files), Some(&folders), &keys);
    let t = c.template("catalogs").unwrap();
    assert_eq!((t.base_url.as_str(), t.limits.per_second), ("https://api.example/p/{project}/{env}", 2));
    assert!(c.template("planted").is_none());
    let i = c.instance(&r).unwrap();
    assert_eq!(i.base_url.as_deref(), Some("https://api.example/x"));
    assert_eq!(i.last_test.as_ref().map(|l| l.at.as_str()), Some("then"));
    assert_eq!(i.fields_set.keys().collect::<Vec<_>>(), ["public_key"]);
    assert!(f.is_on("/w", "catalogs"), "on in both");
    assert!(!f.is_on("/v", "catalogs"), "off in the file stays off");
    assert!(!f.is_on("/x", "catalogs"), "on only in the file is dropped");
    assert_eq!(f.0["/w"].reads.get("catalogs/*/stage"), Some(&Reads::Allow), "the copy's grant is written back");
    // folders.json unreadable: no switch and no grant
    let (c, f) = seal::restored(&copy, None, None, &keys);
    assert!(f.0.values().all(|x| x.on.is_empty() && x.reads.is_empty()), "{f:?}");
    assert_eq!(c.template("catalogs").unwrap().limits, ferrum_vault::model::Limits::default());
    assert!(c.instance(&r).unwrap().last_test.is_none());
}

/// A copy written with a sealed copy has no `agent_mode` member and reads as off. The
/// choice is on only where the copy AND `connections.json` say so: a file on with the copy off is
/// the first drift row (its `now` the plain value, no answer text); a copy on with the file off has
/// no row; Confirm (`of_files`) and Restore (`restored`) never write it on from either side alone.
#[test]
fn a_copy_without_agent_mode_reads_as_off() {
    let c4: Sealed = serde_json::from_value(serde_json::json!({"templates": {}, "instances": {}, "folders": {}, "ca": {}})).unwrap();
    assert!(!c4.agent_mode);
    let on = Sealed { agent_mode: true, ..Sealed::default() };
    let back: Sealed = serde_json::from_str(&serde_json::to_string(&on).unwrap()).unwrap();
    assert!(back.agent_mode, "the copy keeps it");
    let file_on: Connections = serde_json::from_value(serde_json::json!({"version": 1, "agent_mode": true})).unwrap();
    let file_off = Connections::default();
    assert!(file_on.agent_mode && !file_off.agent_mode);
    assert!(!serde_json::to_string(&file_off).unwrap().contains("agent_mode"), "off is not written");
    assert!(!seal::agent_mode_on(&c4, &file_on), "never from the file alone");
    assert!(!seal::agent_mode_on(&on, &file_off), "never from the copy alone");
    assert!(seal::agent_mode_on(&on, &file_on));
    let none = |_: &str| None;
    let d = seal::drift(&file_on, &Folders::default(), Some(&c4), None, &none);
    assert_eq!(d.len(), 1, "{d:#?}");
    assert_eq!((d[0].what.as_str(), d[0].was.as_str(), d[0].now.as_str(), d[0].changed), (seal::AGENT_MODE_ROW, "off", "on", true));
    assert!(!d[0].grants_access, "never ticked into the copy");
    assert!(seal::drift(&file_off, &Folders::default(), Some(&on), None, &none).is_empty(), "an off has no row");
    assert!(seal::drift(&file_on, &Folders::default(), Some(&on), None, &none).is_empty());
    // Confirm: copy AND file
    let list = seal::drift_list(&file_on, &Folders::default(), Some(&c4), None, &none);
    let (s, _) = seal::of_files(&file_on, &Folders::default(), Some(&c4), &list, &Default::default(), &none);
    assert!(!s.agent_mode, "Confirm never adopts the file's on");
    let list = seal::drift_list(&file_off, &Folders::default(), Some(&on), None, &none);
    let (s, _) = seal::of_files(&file_off, &Folders::default(), Some(&on), &list, &Default::default(), &none);
    assert!(!s.agent_mode, "Confirm takes the file's off");
    // Restore: copy AND file; a file that is missing or cannot be read is off
    let keys = |_: &Reference| Default::default();
    assert!(!seal::restored(&c4, Some(&file_on), Some(&Folders::default()), &keys).0.agent_mode);
    assert!(!seal::restored(&on, Some(&file_off), Some(&Folders::default()), &keys).0.agent_mode);
    assert!(!seal::restored(&on, None, None, &keys).0.agent_mode);
    assert!(seal::restored(&on, Some(&file_on), Some(&Folders::default()), &keys).0.agent_mode);
}

/// A mark changed outside Ferrum is named in
/// words in the Review dialog, as every other member is.
#[test]
fn a_changed_mark_is_named_proposal_mark_in_the_review() {
    let mut sealed_t = catalogs("https://api.example");
    sealed_t.proposed = Some(ferrum_vault::model::Proposed { agent: ferrum_vault::model::Proposer::ClaudeCode, on: "2026-12-07".into(), used: false });
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&sealed_t));
    // used set outside, and the mark removed outside: each a row named in words
    for edit in [Some(true), None] {
        let mut files = files_with(std::slice::from_ref(&sealed_t));
        let t = files.template_mut("catalogs").unwrap();
        match edit {
            Some(used) => t.proposed.as_mut().unwrap().used = used,
            None => t.proposed = None,
        }
        let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
        assert_eq!(d.len(), 1, "{d:#?}");
        let r = row(&d, "catalogs: proposal mark");
        assert!(r.changed);
        assert!(!d.iter().any(|r| r.what.contains("proposed")), "{d:#?}");
    }
    // a mark added outside to a key the user added himself
    let plain = catalogs("https://api.example");
    let mut copy = Sealed::default();
    copy.templates.insert("catalogs".into(), sealable(&plain));
    let files = files_with(&[sealed_t]);
    let d = seal::drift(&files, &Folders::default(), Some(&copy), None, &|_| None);
    row(&d, "catalogs: proposal mark");
}

/// `catalogs` with a budget of `per_day` agents' calls in 24 hours (None: no budget).
fn budgeted(per_day: Option<u32>) -> Template {
    let mut t = catalogs("https://api.example");
    t.limits.per_day = per_day;
    t
}

/// A copy holding `t` as saved.
fn copy_of(t: &Template) -> Sealed {
    let mut copy = Sealed::default();
    copy.templates.insert(t.name.clone(), sealable(t));
    copy
}

#[test]
fn the_copy_keeps_a_keys_daily_budget_and_no_other_limit() {
    let mut t = budgeted(Some(40));
    (t.limits.per_second, t.limits.concurrent, t.limits.timeout_secs) = (7, 2, 9);
    assert_eq!(sealable(&t).limits, ferrum_vault::model::Limits { per_day: Some(40), ..Default::default() });
    assert_ne!(seal::template_digest(&t), seal::template_digest(&budgeted(Some(41))), "a form opened on another budget is another form");
    assert!(!seal::same_as_sealed(&budgeted(Some(41)), &sealable(&t)));
}

#[test]
fn calls_use_the_stricter_daily_budget_of_the_copy_and_the_file() {
    // (the copy's, the file's, the one calls are judged on)
    for (copy, file, calls) in [(Some(5), Some(5), Some(5)), (Some(5), None, Some(5)), (Some(5), Some(9), Some(5)), (Some(5), Some(3), Some(3)), (None, Some(4), Some(4)), (None, None, None)] {
        let got = seal::template_for_calls(&copy_of(&budgeted(copy)), &files_with(&[budgeted(file)]), "catalogs").unwrap().limits.per_day;
        assert_eq!(got, calls, "copy {copy:?}, file {file:?}");
    }
    // a key the files no longer hold keeps the copy's budget
    assert_eq!(seal::template_for_calls(&copy_of(&budgeted(Some(5))), &Connections::default(), "catalogs").unwrap().limits.per_day, Some(5));
    // the other limits are the file's
    let mut f = budgeted(Some(5));
    f.limits.per_second = 1;
    assert_eq!(seal::template_for_calls(&copy_of(&budgeted(Some(5))), &files_with(&[f]), "catalogs").unwrap().limits.per_second, 1);
}

#[test]
fn a_daily_budget_edited_in_the_file_is_a_changed_row() {
    let copy = copy_of(&budgeted(Some(40)));
    let rows = |file: Option<u32>| seal::drift(&files_with(&[budgeted(file)]), &Folders::default(), Some(&copy), None, &|_| None);
    assert!(rows(Some(40)).is_empty());
    let d = rows(Some(4000));
    let r = row(&d, "catalogs: calls per 24 hours");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), ("40", "4000", true));
    let d = rows(None);
    let r = row(&d, "catalogs: calls per 24 hours");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), ("40", seal::NONE, true));
    // a budget only the file holds: no row while the copy does not hold budgets yet (it takes
    // the file's when the vault opens); a row to confirm once it does
    let mut without = copy_of(&budgeted(None));
    without.budgets_to_take = true;
    let d = seal::drift(&files_with(&[budgeted(Some(7))]), &Folders::default(), Some(&without), None, &|_| None);
    assert!(d.is_empty(), "{d:?}");
    without.budgets_to_take = false;
    let d = seal::drift(&files_with(&[budgeted(Some(7))]), &Folders::default(), Some(&without), None, &|_| None);
    let r = row(&d, "catalogs: calls per 24 hours");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), (seal::NONE, "7", true));
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(seal::template_for_calls(&without, &files_with(&[budgeted(Some(7))]), "catalogs").unwrap().limits.per_day, Some(7), "it applies to agents meanwhile");
    // a key the copy does not hold: its budget is one of the rows to confirm
    let d = seal::drift(&files_with(&[budgeted(Some(7))]), &Folders::default(), Some(&Sealed::default()), None, &|_| None);
    let r = row(&d, "catalogs: calls per 24 hours");
    assert_eq!((r.was.as_str(), r.now.as_str(), r.changed), (seal::NOT_CONFIRMED, "7", false));
}

#[test]
fn confirm_takes_the_files_daily_budget_and_restore_writes_the_copys_back() {
    let copy = copy_of(&budgeted(Some(40)));
    let mut edited = budgeted(Some(4000));
    edited.limits.per_second = 2;
    let files = files_with(&[edited]);
    let none = |_: &str| -> Option<Vec<u8>> { None };
    let list = seal::drift_list(&files, &Folders::default(), Some(&copy), None, &none);
    let (confirmed, _) = seal::of_files(&files, &Folders::default(), Some(&copy), &list, &Default::default(), &none);
    assert_eq!(confirmed.templates["catalogs"].limits.per_day, Some(4000));
    let keys = |_: &Reference| std::collections::BTreeMap::new();
    let (restored, _) = seal::restored(&copy, Some(&files), None, &keys);
    let l = restored.template("catalogs").unwrap().limits;
    assert_eq!((l.per_day, l.per_second), (Some(40), 2), "the budget is the copy's, the other limits the file's");
    let (restored, _) = seal::restored(&copy, None, None, &keys);
    assert_eq!(restored.template("catalogs").unwrap().limits.per_day, Some(40));
}

#[test]
fn the_copy_takes_the_files_budgets_once_and_never_again() {
    let files = files_with(&[budgeted(Some(7))]);
    // a copy written before budgets were kept holds none
    let mut copy = copy_of(&budgeted(None));
    assert!(!seal::budgets_to_adopt(&copy), "a copy made by this version holds the budgets");
    copy.budgets_to_take = true;
    // (the restored files keep a budget such a copy has not taken yet)
    let keys = |_: &Reference| std::collections::BTreeMap::new();
    assert_eq!(seal::restored(&copy, Some(&files), None, &keys).0.template("catalogs").unwrap().limits.per_day, Some(7));
    assert!(seal::adopt_budgets(&mut copy, &files));
    assert_eq!((copy.templates["catalogs"].limits.per_day, copy.budgets_to_take), (Some(7), false));
    assert!(!seal::budgets_to_adopt(&copy));
    // from then on nothing is taken from the files: not a raised, lowered or removed budget
    for file in [Some(7000), Some(1), None] {
        assert!(!seal::adopt_budgets(&mut copy, &files_with(&[budgeted(file)])));
        assert_eq!(copy.templates["catalogs"].limits.per_day, Some(7));
    }
    // nor a budget added to a key that has none: it is a row, and Restore takes it out again
    let mut none = copy_of(&budgeted(None));
    none.budgets_to_take = true;
    assert!(seal::adopt_budgets(&mut none, &files_with(&[budgeted(None)])));
    assert!(!seal::adopt_budgets(&mut none, &files));
    assert_eq!(none.templates["catalogs"].limits.per_day, None);
    assert_eq!(seal::restored(&none, Some(&files), None, &keys).0.template("catalogs").unwrap().limits.per_day, None);
    // a key the copy does not hold is not taken in
    let mut empty = Sealed { budgets_to_take: true, ..Sealed::default() };
    assert!(seal::adopt_budgets(&mut empty, &files));
    assert!(empty.templates.is_empty());
    // Confirm makes a copy that holds the budgets
    let none_ca = |_: &str| -> Option<Vec<u8>> { None };
    let list = seal::drift_list(&files, &Folders::default(), None, None, &none_ca);
    assert!(!seal::of_files(&files, &Folders::default(), None, &list, &Default::default(), &none_ca).0.budgets_to_take);
}
