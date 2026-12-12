//! Import and rotation inside the service, previous
//! keys, folder switches, the log, export, rename and Forget All Keys. No real network: the
//! catalogs fixture on 127.0.0.1.

#[path = "opened/mod.rs"]
mod opened; // The based_on of the saves

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ferrum_vault::engine::SystemClock;
use ferrum_vault::fake_http::{CatalogKey, Fault, FakeServer, Script};
use ferrum_vault::import::{Format, Source, Status};
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::{Instance, Reference, Template};
use ferrum_vault::secret::SecretValue;
use ferrum_vault::service::*;
use ferrum_vault::vault_file::{KdfParams, Unlock, VAULT_FILE, VaultFile};

const CSV: &str = include_str!("fixtures/catalogs-keys.csv");
const PASS: &str = "correct horse battery staple";

fn config(dir: &Path, ks: Arc<MemoryKeyStore>) -> ServiceConfig {
    ServiceConfig {
        config_dir: dir.to_path_buf(),
        keystore: ks,
        clock: Arc::new(SystemClock::new()),
        wall: std::sync::Arc::new(std::time::SystemTime::now), // (the new ServiceConfig member wall)
        kdf: KdfParams { m_kib: 64, t: 1, p: 1 },
        protection_switch: false, // (the new ServiceConfig member; no switch here)
        os_roots: false,
        version: "test".into(),
        user_key: None,
    }
}

fn template(origin: &str) -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "catalogs",
        "base_url": format!("{origin}/p/{{project}}/{{env}}"),
        "has_projects": true,
        "environments": [{"name": "stage"}, {"name": "tst"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "test": {"method": "GET", "path": "/echo", "expect": "200-299"},
        "limits": {"per_second": 100, "concurrent": 8}
    }))
    .unwrap()
}

fn reference(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

fn reference_of(k: &CatalogKey) -> Reference {
    reference(&format!("catalogs/{}/{}", k.project, k.env))
}

fn save_as(k: &CatalogKey, pair: &CatalogKey) -> Command {
    Command::SaveInstance {
        based_on: None, // The new member (the digest of the entry the form opened on)
        instance: Instance::new(&reference_of(k)),
        secrets: vec![
            ("public_key".into(), SecretValue::from_str_copy(&pair.public_key)),
            ("secret_key".into(), SecretValue::from_str_copy(&pair.secret_key)),
        ],
        keep_previous: false,
        seen: None, test_first: false,
    }
}

/// The fixture's CSV with `edit` applied to each key line (index from 0).
fn csv_with(edit: impl Fn(usize, &str) -> String) -> String {
    let mut out = String::new();
    for (i, line) in CSV.lines().enumerate() {
        out.push_str(&if i == 0 { line.to_string() } else { edit(i - 1, line) });
        out.push('\n');
    }
    out
}

/// A line with its secret key changed (still holding "canary").
fn rotated(line: &str) -> String {
    format!("{line}-rotated")
}

struct Fixture {
    d: tempfile::TempDir,
    cfg: PathBuf,
    ks: Arc<MemoryKeyStore>,
    server: FakeServer,
    keys: Vec<CatalogKey>,
    s: Service,
    rx: Receiver<Event>,
    last: Option<Arc<Snapshot>>,
    progress: Vec<(u64, usize, usize, usize)>,
    early: Vec<(u64, Result<Outcome, Failure>)>,
}

impl Fixture {
    fn new(ks: MemoryKeyStore, script: impl FnOnce(&mut Script)) -> Fixture {
        let (mut sc, keys) = Script::catalogs(CSV);
        script(&mut sc);
        let server = FakeServer::start(sc).unwrap();
        let d = tempfile::tempdir().unwrap();
        let cfg = d.path().join("config");
        let ks = Arc::new(ks);
        let (s, rx) = Service::start(config(&cfg, ks.clone()), Arc::new(|| {}));
        let mut f = Fixture { d, cfg, ks, server, keys, s, rx, last: None, progress: Vec::new(), early: Vec::new() };
        f.run(Command::Load).unwrap();
        let t = template(&f.server.origin());
        f.run(Command::SaveTemplate { based_on: None, template: t, ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
        f
    }

    fn run(&mut self, c: Command) -> Result<Outcome, Failure> {
        // A save is sent as a form opened on the files as they are now
        let c = opened::opened(&self.cfg, c);
        let id = self.s.send(c);
        self.wait(id)
    }

    fn wait(&mut self, id: u64) -> Result<Outcome, Failure> {
        if let Some(i) = self.early.iter().position(|(got, _)| *got == id) {
            return self.early.remove(i).1;
        }
        loop {
            match self.rx.recv_timeout(Duration::from_secs(30)).expect("no event within 30 s") {
                Event::Snapshot(s) => self.last = Some(s),
                Event::TestProgress { run, done, total, failed } => self.progress.push((run, done, total, failed)),
                Event::Finished { id: got, result } if got == id => return result,
                Event::Finished { id: got, result } => self.early.push((got, result)),
                Event::HubRecord { .. } => {} // (the new event; no hub call here)
            }
        }
    }

    fn snap(&self) -> &Snapshot {
        self.last.as_ref().expect("a snapshot")
    }

    fn root(&self) -> PathBuf {
        self.cfg.join(ferrum_vault::store::DIR_NAME)
    }

    /// Write `text` to a file outside the config directory.
    fn file(&self, name: &str, text: &[u8]) -> PathBuf {
        let p = self.d.path().join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    fn parse(&mut self, source: ImportSource) -> Result<ImportPreview, Failure> {
        match self.run(Command::ImportParse { template: "catalogs".into(), source, format: None, mapping: None, env_pattern: None }) {
            Ok(Outcome::Preview(p)) => Ok(*p),
            Ok(o) => panic!("expected a preview, got {o:?}"),
            Err(e) => Err(e),
        }
    }

    fn parse_text(&mut self, name: &str, text: &str) -> ImportPreview {
        let p = self.file(name, text.as_bytes());
        self.parse(ImportSource::File(p)).unwrap()
    }

    fn apply(&mut self, import: u64, test_first: bool) -> Result<(ApplyReportOf, usize, u64), Failure> {
        match self.run(Command::ImportApply { import, seen: None, test_first })? {
            Outcome::Imported { report, failed_tests, vault_writes, .. } => {
                Ok((ApplyReportOf { new: report.new, replaced: report.replaced, unchanged: report.unchanged, errors: report.errors }, failed_tests, vault_writes))
            }
            o => panic!("expected Imported, got {o:?}"),
        }
    }

    fn count(&self) -> usize {
        self.snap().connections.instances_of("catalogs").count()
    }

    fn vault_bytes(&self) -> Option<Vec<u8>> {
        std::fs::read(self.root().join(VAULT_FILE)).ok()
    }

    fn test_one(&mut self, r: &Reference) -> Option<u16> {
        match self.run(Command::Test { refs: vec![r.clone()] }) {
            Ok(Outcome::Tests { done: 1, .. }) => {}
            o => panic!("expected one test, got {o:?}"),
        }
        self.snap().connections.instance(r).and_then(|i| i.last_test.as_ref()).and_then(|t| t.status)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ApplyReportOf {
    new: usize,
    replaced: usize,
    unchanged: usize,
    errors: usize,
}

fn all_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() { all_files(&p, out) } else { out.push(p) }
    }
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

#[test]
fn the_150_row_file_is_one_vault_write() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let path = f.file("catalogs-keys.csv", CSV.as_bytes());
    let p = f.parse(ImportSource::File(path.clone())).unwrap();
    assert_eq!(p.format, Format::Csv);
    assert_eq!(p.template, "catalogs");
    assert_eq!(p.headers, vec!["project", "env", "public_key", "secret_key"]);
    assert!(p.mapping.is_some());
    assert!(p.can_test);
    assert_eq!(p.path.as_deref(), Some(path.as_path()));
    assert_eq!((p.summary.total, p.summary.new, p.summary.replace, p.summary.unchanged, p.summary.errors), (150, 150, 0, 0, 0));
    assert_eq!(p.rows.len(), 150);
    let (report, failed, writes) = f.apply(p.import, false).unwrap();
    assert_eq!(report, ApplyReportOf { new: 150, replaced: 0, unchanged: 0, errors: 0 });
    assert_eq!(failed, 0);
    assert_eq!(writes, 1);
    assert_eq!(f.count(), 150);
    // The import is gone after it was applied.
    assert_eq!(f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err().code, FailureCode::Gone);
    // The keys work.
    let r = reference_of(&f.keys[7].clone());
    assert_eq!(f.test_one(&r), Some(200));
}

#[test]
fn the_preview_holds_no_value() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    let d = format!("{p:?}");
    assert!(!d.contains("canary"), "{d}");
    assert!(!format!("{:?}", Command::ImportParse { template: "catalogs".into(), source: ImportSource::Bytes(Source::from_bytes(CSV.as_bytes().to_vec())), format: None, mapping: None, env_pattern: None }).contains("canary"));
    assert!(p.rows.iter().all(|r| !r.fields_text().contains("canary")));
}

#[test]
fn a_second_import_is_unchanged_and_a_changed_key_replaces() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    let p = f.parse_text("keys.csv", CSV);
    assert_eq!((p.summary.unchanged, p.summary.new, p.summary.replace), (150, 0, 0));
    // Nothing can be imported: Import is unavailable and nothing is written.
    let before = f.vault_bytes();
    assert_eq!(f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err().code, FailureCode::Invalid);
    assert_eq!(f.vault_bytes(), before);
    let changed = [0usize, 1, 2, 20, 40, 60, 80, 100, 120];
    let text = csv_with(|i, l| if changed.contains(&i) { rotated(l) } else { l.to_string() });
    let p = f.parse_text("keys.csv", &text);
    assert_eq!((p.summary.replace, p.summary.unchanged), (9, 141));
    let (report, _, writes) = f.apply(p.import, false).unwrap();
    assert_eq!((report.replaced, report.unchanged, writes), (9, 141, 1));
    let want: std::collections::BTreeSet<String> = changed.iter().map(|&i| reference_of(&f.keys[i]).to_string()).collect();
    assert_eq!(f.snap().previous, want);
}

#[test]
fn restore_previous_swaps_back_per_project() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    let changed = [0usize, 1, 2, 3, 50, 100];
    let text = csv_with(|i, l| if changed.contains(&i) { rotated(l) } else { l.to_string() });
    let p = f.parse_text("keys.csv", &text);
    f.apply(p.import, false).unwrap();
    let catalog = reference_of(&f.keys[0].clone());
    assert_eq!(f.test_one(&catalog), Some(401), "the rotated key is wrong for the fake");
    let n_catalog = changed.iter().filter(|&&i| f.keys[i].project == "catalog").count();
    assert!(n_catalog > 0);
    match f.run(Command::RestorePrevious { template: "catalogs".into(), project: Some("catalog".into()), environment: None }) {
        Ok(Outcome::Restored(n)) => assert_eq!(n, n_catalog),
        o => panic!("{o:?}"),
    }
    assert_eq!(f.test_one(&catalog), Some(200));
    // Another project's rotated key stays.
    let other = reference_of(&f.keys[50].clone());
    assert_eq!(f.test_one(&other), Some(401));
    // Forget Previous drops the previous values of that project.
    f.run(Command::ForgetPrevious { template: "catalogs".into(), project: Some("catalog".into()), environment: None }).unwrap();
    assert!(!f.snap().previous.contains(&catalog.to_string()));
    assert!(f.snap().previous.contains(&other.to_string()));
    match f.run(Command::RestorePrevious { template: "catalogs".into(), project: Some("catalog".into()), environment: None }) {
        Ok(Outcome::Restored(0)) => {}
        o => panic!("{o:?}"),
    }
}

#[test]
fn test_first_imports_only_the_keys_that_pass() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let wrong = [5usize, 70, 149];
    let text = csv_with(|i, l| if wrong.contains(&i) { rotated(l) } else { l.to_string() });
    let p = f.parse_text("keys.csv", &text);
    let id = f.s.send(Command::ImportApply { import: p.import, seen: None, test_first: true });
    let (report, failed, writes) = match f.wait(id).unwrap() {
        Outcome::Imported { report, failed_tests, vault_writes, .. } => (report, failed_tests, vault_writes),
        o => panic!("{o:?}"),
    };
    assert_eq!((report.new, failed, writes), (147, 3, 1));
    assert_eq!(report.errors, 3);
    assert_eq!(f.count(), 147);
    for i in wrong {
        assert!(f.snap().connections.instance(&reference_of(&f.keys[i])).is_none());
    }
    let last = *f.progress.last().expect("progress");
    assert_eq!(last, (id, 150, 150, 3));
    // The passing keys carry their test.
    let r = reference_of(&f.keys[0]);
    assert_eq!(f.snap().connections.instance(&r).unwrap().last_test.as_ref().unwrap().status, Some(200));
}

#[test]
fn cancel_stops_a_test_first_import_and_writes_nothing() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |sc| {
        sc.faults.insert("catalog".into(), Fault { delay_ms: 2000, ..Fault::default() });
    });
    let p = f.parse_text("keys.csv", CSV);
    let id = f.s.send(Command::ImportApply { import: p.import, seen: None, test_first: true });
    f.run(Command::CancelTests { run: id }).unwrap();
    match f.wait(id) {
        Ok(Outcome::Tests { cancelled: true, .. }) => {}
        o => panic!("{o:?}"),
    }
    assert_eq!(f.count(), 0);
    assert!(f.vault_bytes().is_none());
    // The import is still there; it can be discarded.
    f.run(Command::ImportDiscard { import: p.import }).unwrap();
    assert_eq!(f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err().code, FailureCode::Gone);
}

#[test]
fn odd_files_never_write_anything() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let k = f.keys[0].clone();
    f.run(save_as(&k, &k)).unwrap();
    let vault = f.vault_bytes().expect("a vault");
    // (The fixture's lines end in CRLF: the clean file is the LF one.)
    let lf = CSV.replace("\r\n", "\n");
    let clean = f.parse_text("clean.csv", &lf);

    // Empty.
    let e = f.parse(ImportSource::Bytes(Source::from_bytes(Vec::new()))).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (FailureCode::Invalid, "The file has no rows."));
    let empty = f.file("empty.csv", b"");
    let e = f.parse(ImportSource::File(empty)).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (FailureCode::Invalid, "The file has no rows."));
    let e = f.parse(ImportSource::Bytes(Source::from_bytes(b"project,env,public_key,secret_key\n".to_vec()))).unwrap_err();
    assert_eq!((e.code, e.message.as_str()), (FailureCode::Invalid, "The file has no rows."));

    // Over 8 MiB.
    let big = f.file("big.csv", &vec![b'a'; 9 << 20]);
    let e = f.parse(ImportSource::File(big)).unwrap_err();
    assert_eq!(e.code, FailureCode::Invalid);
    assert!(e.message.contains("8 MiB"), "{}", e.message);
    let e = f.parse(ImportSource::Bytes(Source::from_bytes(vec![b'a'; 9 << 20]))).unwrap_err();
    assert!(e.message.contains("8 MiB"), "{}", e.message);

    // Binary.
    let mut x: u32 = 0x1234_5678;
    let bytes: Vec<u8> = (0..512)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect();
    let bin = f.file("random.csv", &bytes);
    match f.parse(ImportSource::File(bin)) {
        Err(e) => assert_eq!(e.code, FailureCode::Invalid, "{e:?}"),
        Ok(p) => {
            assert_eq!(p.summary.new + p.summary.replace, 0);
            assert_eq!(f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err().code, FailureCode::Invalid);
        }
    }

    // BOM and CRLF: the same preview as the clean file.
    let crlf = format!("\u{feff}{}", lf.replace('\n', "\r\n"));
    let p = f.parse_text("bom.csv", &crlf);
    assert_eq!(p.summary, clean.summary);
    assert_eq!(p.summary.errors, 0);
    assert_eq!(format!("{:?}", p.rows), format!("{:?}", clean.rows));
    assert_eq!(p.headers, clean.headers);

    // One instance named twice.
    let mut lines = CSV.lines();
    let twice = format!("{}\n{}\n{}\n", lines.next().unwrap(), lines.nth(5).unwrap(), rotated(CSV.lines().nth(6).unwrap()));
    let p = f.parse_text("twice.csv", &twice);
    assert_eq!((p.summary.total, p.summary.new, p.summary.errors), (2, 1, 1));
    assert!(matches!(p.rows[0].status, Status::New));
    match &p.rows[1].status {
        Status::Error(why) => assert!(why.contains("listed twice"), "{why}"),
        s => panic!("{s:?}"),
    }

    // Every row an error: Import is unavailable.
    let bad = "project,env,public_key,secret_key\nx,nowhere,pk-ex-0000000001,sk-ex-canary-0000000001\n";
    let p = f.parse_text("bad.csv", bad);
    assert_eq!(p.summary.errors, 1);
    let e = f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err();
    assert_eq!(e.code, FailureCode::Invalid);

    assert_eq!(f.vault_bytes().as_deref(), Some(vault.as_slice()));
    assert_eq!(f.count(), 1);
}

#[test]
fn a_template_deleted_under_a_preview_imports_nothing() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    f.run(Command::DeleteTemplate { name: "catalogs".into() }).unwrap();
    let e = f.run(Command::ImportApply { import: p.import, seen: None, test_first: false }).unwrap_err();
    assert_eq!(e.code, FailureCode::Gone);
    assert!(f.snap().connections.templates.is_empty());
    assert!(f.snap().connections.instances.is_empty());
    assert!(f.vault_bytes().is_none());

    // An environment removed under a preview: its rows are error rows.
    let t = template(&f.server.origin());
    f.run(Command::SaveTemplate { based_on: None, template: t.clone(), ca_seen: None, seen: None, replaces: None }).unwrap(); // The new based_on member
    let p = f.parse_text("keys.csv", CSV);
    assert_eq!(p.summary.new, 150);
    let mut t2 = t;
    t2.environments.retain(|e| e.name != "tst");
    f.run(Command::SaveTemplate { based_on: None, template: t2, ca_seen: None, seen: None, replaces: Some("catalogs".into()) }).unwrap(); // The new based_on member
    let (report, _, _) = f.apply(p.import, false).unwrap();
    assert_eq!((report.new, report.errors), (100, 50));
    assert_eq!(f.count(), 100);
    assert!(f.snap().connections.instances.iter().all(|i| i.environment != "tst"));
}

#[test]
fn the_file_is_not_kept() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    let mut files = Vec::new();
    all_files(&f.cfg, &mut files);
    assert!(files.iter().any(|p| p.ends_with(VAULT_FILE)));
    for p in &files {
        assert!(!contains(&std::fs::read(p).unwrap(), "canary"), "{} holds a value", p.display());
    }
}

#[test]
fn set_folder_writes_folders_json() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    f.run(Command::SetFolder { folder: "/w".into(), template: "catalogs".into(), seen: None, on: true }).unwrap();
    assert!(f.snap().folders.is_on("/w", "catalogs"));
    let text = std::fs::read_to_string(f.root().join("folders.json")).unwrap();
    assert!(text.contains("catalogs"), "{text}");
    f.run(Command::SetFolder { folder: "/w".into(), template: "catalogs".into(), seen: None, on: false }).unwrap();
    assert!(!f.snap().folders.is_on("/w", "catalogs"));
    assert_eq!(f.run(Command::SetFolder { folder: "/w".into(), template: "nothing".into(), seen: None, on: true }).unwrap_err().code, FailureCode::Gone);
}

#[test]
fn read_log_returns_formatted_lines_and_clear_empties_it() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let keys: Vec<CatalogKey> = f.keys[..4].to_vec();
    for k in &keys {
        f.run(save_as(k, k)).unwrap();
    }
    for k in &keys {
        f.test_one(&reference_of(k));
    }
    let log = |f: &mut Fixture, project: Option<&str>, last: usize| match f.run(Command::ReadLog { template: "catalogs".into(), project: project.map(Into::into), environment: None, last }) {
        Ok(Outcome::Log(lines)) => lines,
        o => panic!("{o:?}"),
    };
    let lines = log(&mut f, None, 100);
    assert_eq!(lines.len(), 4, "{lines:?}");
    for (l, k) in lines.iter().zip(&keys) {
        assert!(l.contains(&reference_of(k).to_string()), "{l}");
        assert!(l.contains("GET") && l.contains("200") && l.contains("test"), "{l}");
        assert!(!l.contains("canary"));
    }
    let last = log(&mut f, None, 1);
    assert_eq!(last, vec![lines[3].clone()]);
    let catalog = log(&mut f, Some("catalog"), 100);
    assert_eq!(catalog.len(), keys.iter().filter(|k| k.project == "catalog").count());
    f.run(Command::ClearLog { template: "catalogs".into() }).unwrap();
    assert!(log(&mut f, None, 100).is_empty());
}

#[test]
fn export_has_templates_and_names_and_no_key() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let k = f.keys[0].clone();
    f.run(save_as(&k, &k)).unwrap();
    let out = f.d.path().join("export.json");
    match f.run(Command::ExportTemplates { path: out.clone() }) {
        Ok(Outcome::Exported(p)) => assert_eq!(p, out),
        o => panic!("{o:?}"),
    }
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("contains_no_keys"), "{text}");
    assert!(text.contains("catalogs/catalog/stage"), "{text}");
    assert!(!text.contains("canary"), "{text}");
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["ferrum_connections_export"], 1);
    assert_eq!(v["contains_no_keys"], true);
    assert_eq!(v["templates"][0]["name"], "catalogs");
    assert_eq!(v["instances"], serde_json::json!(["catalogs/catalog/stage"]));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

/// Nothing under the connections directory can be an export's target: not its root, not
/// the call log, not a folder that does not exist yet.
#[test]
fn export_never_writes_into_the_connections_directory() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let root = f.cfg.join(ferrum_vault::store::DIR_NAME);
    let log = root.join("log");
    std::fs::create_dir_all(&log).unwrap();
    let call_log = log.join("catalogs.log");
    std::fs::write(&call_log, "a call log\n").unwrap();
    for target in [root.join("export.json"), call_log.clone(), log.join("new.json"), root.join("new").join("x.json"), log.join("..").join("x.json")] {
        match f.run(Command::ExportTemplates { path: target.clone() }) {
            Err(e) => assert!(e.message.contains("outside the vault folder"), "{target:?}: {e:?}"),
            o => panic!("{target:?} was written: {o:?}"),
        }
        if target != call_log {
            assert!(!target.exists(), "{target:?}");
        }
    }
    assert_eq!(std::fs::read_to_string(&call_log).unwrap(), "a call log\n", "the call log was overwritten");
}

#[test]
fn rename_template_moves_the_secrets() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let keys: Vec<CatalogKey> = f.keys[..3].to_vec();
    for k in &keys {
        f.run(save_as(k, k)).unwrap();
    }
    f.run(Command::SetFolder { folder: "/w".into(), template: "catalogs".into(), seen: None, on: true }).unwrap();
    f.run(Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "towns".into() }).unwrap();
    assert!(f.snap().connections.template("catalogs").is_none());
    assert_eq!(f.snap().connections.instances_of("towns").count(), 3);
    assert!(f.snap().folders.is_on("/w", "towns"));
    assert!(!f.snap().folders.is_on("/w", "catalogs"));
    let towns = reference("towns/catalog/stage");
    assert_eq!(f.test_one(&towns), Some(200));
    // Duplicate copies the template only.
    f.run(Command::DuplicateTemplate { from: "towns".into(), seen: None, to: "cities".into() }).unwrap();
    assert!(f.snap().connections.template("cities").is_some());
    assert_eq!(f.snap().connections.instances_of("cities").count(), 0);
    assert_eq!(f.run(Command::RenameTemplate { from: "towns".into(), seen: None, to: "cities".into() }).unwrap_err().code, FailureCode::Invalid);
    assert_eq!(f.run(Command::RenameTemplate { from: "gone".into(), seen: None, to: "other".into() }).unwrap_err().code, FailureCode::Gone);
    // Rename a project.
    f.run(Command::RenameProject { template: "towns".into(), from: "catalog".into(), to: "borough".into() }).unwrap();
    assert!(f.snap().connections.instance(&towns).is_none());
    assert_eq!(f.test_one(&reference("towns/borough/stage")), Some(200));
    // Only the vault's names changed: no value is left under an old name.
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*f.ks)).unwrap();
    let ids: Vec<String> = v.ids().map(|i| i.as_str().to_string()).collect();
    assert_eq!(ids.len(), 6, "{ids:?}");
    assert!(ids.iter().all(|i| i.starts_with("conn:towns/")), "{ids:?}");
    assert!(!ids.iter().any(|i| i.contains("/catalog/")), "{ids:?}");
}

#[test]
fn forget_all_keys_clears_every_field() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    f.run(Command::ForgetAllKeys).unwrap();
    assert_eq!(f.count(), 150);
    assert!(f.snap().connections.instances.iter().all(|i| i.fields_set.is_empty()));
    let v = VaultFile::open(&f.root(), Unlock::KeyStore(&*f.ks)).unwrap();
    assert!(v.is_empty());
    let on_disk: ferrum_vault::model::Connections = serde_json::from_str(&std::fs::read_to_string(f.root().join("connections.json")).unwrap()).unwrap();
    assert!(on_disk.instances.iter().all(|i| i.fields_set.is_empty()));
}

// --- results in flight -------------------------------------------------------------------

#[test]
fn a_rename_drops_a_result_in_flight() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |sc| {
        sc.faults.insert("catalog".into(), Fault { delay_ms: 400, ..Fault::default() });
    });
    let k = f.keys[0].clone();
    f.run(save_as(&k, &k)).unwrap();
    let old = reference_of(&k);
    let run = f.s.send(Command::Test { refs: vec![old.clone()] });
    f.run(Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "towns".into() }).unwrap();
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, .. })));
    let new = reference("towns/catalog/stage");
    assert!(f.snap().connections.instance(&old).is_none(), "the old name is not recreated");
    assert!(f.snap().connections.template("catalogs").is_none());
    assert!(f.snap().connections.instance(&new).unwrap().last_test.is_none(), "not written to the new name");

    // The same for a project.
    let run = f.s.send(Command::Test { refs: vec![new.clone()] });
    f.run(Command::RenameProject { template: "towns".into(), from: "catalog".into(), to: "borough".into() }).unwrap();
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, .. })));
    assert!(f.snap().connections.instance(&new).is_none());
    assert!(f.snap().connections.instance(&reference("towns/borough/stage")).unwrap().last_test.is_none());
    let on_disk: ferrum_vault::model::Connections = serde_json::from_str(&std::fs::read_to_string(f.root().join("connections.json")).unwrap()).unwrap();
    assert!(on_disk.instances.iter().all(|i| i.last_test.is_none()));
}

/// Wait until the fake received `n` requests (the test's keys were read and sent).
fn sent(f: &Fixture, n: usize) {
    let end = std::time::Instant::now() + Duration::from_secs(10);
    while f.server.requests().len() < n {
        assert!(std::time::Instant::now() < end, "the request was not sent");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A -> B -> A while a test of A runs: the instance is back with the same fields, so only
/// the rename's own invalidation keeps the stale result out.
#[test]
fn a_template_rename_round_trip_drops_a_result_in_flight() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |sc| {
        sc.faults.insert("catalog".into(), Fault { delay_ms: 400, ..Fault::default() });
    });
    let k = f.keys[0].clone();
    // (The fake answers a wrong key at once, before the delay: use the right ones.)
    f.run(save_as(&k, &k)).unwrap();
    let r = reference_of(&k);
    let fields = f.snap().connections.instance(&r).unwrap().fields_set.clone();

    let run = f.s.send(Command::Test { refs: vec![r.clone()] });
    sent(&f, 1);
    f.run(Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "towns".into() }).unwrap();
    f.run(Command::RenameTemplate { from: "towns".into(), seen: None, to: "catalogs".into() }).unwrap();
    assert_eq!(f.snap().connections.instance(&r).unwrap().fields_set, fields, "the round trip keeps the fields");
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, failed: 0, .. })), "the stale result is a pass");
    assert!(f.snap().connections.instance(&r).unwrap().last_test.is_none(), "template round trip: a stale result was written");

}

#[test]
fn a_project_rename_round_trip_drops_a_result_in_flight() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |sc| {
        sc.faults.insert("catalog".into(), Fault { delay_ms: 400, ..Fault::default() });
    });
    let k = f.keys[0].clone();
    f.run(save_as(&k, &k)).unwrap();
    let r = reference_of(&k);
    let fields = f.snap().connections.instance(&r).unwrap().fields_set.clone();
    let run = f.s.send(Command::Test { refs: vec![r.clone()] });
    sent(&f, 1);
    f.run(Command::RenameProject { template: "catalogs".into(), from: "catalog".into(), to: "borough".into() }).unwrap();
    f.run(Command::RenameProject { template: "catalogs".into(), from: "borough".into(), to: "catalog".into() }).unwrap();
    assert_eq!(f.snap().connections.instance(&r).unwrap().fields_set, fields);
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, failed: 0, .. })), "the stale result is a pass");
    assert!(f.snap().connections.instance(&r).unwrap().last_test.is_none(), "project round trip: a stale result was written");
}

#[test]
fn an_import_or_restore_drops_a_result_in_flight() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |sc| {
        sc.faults.insert("catalog".into(), Fault { delay_ms: 400, ..Fault::default() });
    });
    let (a, b) = (f.keys[0].clone(), f.keys[1].clone());
    // Wrong keys for `a`: its test fails (401) unless the result is dropped.
    f.run(save_as(&a, &b)).unwrap();
    let r = reference_of(&a);
    let run = f.s.send(Command::Test { refs: vec![r.clone()] });
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    // (The worker reads the keys when it sends: old or new, the result is stale.)
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, .. })));
    assert!(f.snap().connections.instance(&r).unwrap().last_test.is_none(), "a stale result on fresh keys");

    // Restore Previous brings the wrong keys back while a test of the right ones runs.
    assert!(f.snap().previous.contains(&r.to_string()));
    let run = f.s.send(Command::Test { refs: vec![r.clone()] });
    f.run(Command::RestorePrevious { template: "catalogs".into(), project: Some("catalog".into()), environment: Some("stage".into()) }).unwrap();
    assert!(matches!(f.wait(run), Ok(Outcome::Tests { done: 1, .. })));
    assert!(f.snap().connections.instance(&r).unwrap().last_test.is_none(), "a stale result on restored keys");
}

#[test]
fn a_locked_vault_refuses_and_writes_nothing() {
    let mut f = Fixture::new(MemoryKeyStore::unavailable("no keyring"), |_| {});
    f.run(Command::SetPassphrase { new: SecretValue::from_str_copy(PASS) }).unwrap();
    let p = f.parse_text("keys.csv", CSV);
    f.apply(p.import, false).unwrap();
    let changed = csv_with(|i, l| if i < 3 { rotated(l) } else { l.to_string() });
    let p = f.parse_text("keys.csv", &changed);
    f.apply(p.import, false).unwrap();
    f.run(Command::Lock).unwrap();
    let files = |f: &Fixture| (f.vault_bytes(), std::fs::read(f.root().join("connections.json")).unwrap());
    let before = files(&f);
    let commands = [
        Command::RenameTemplate { from: "catalogs".into(), seen: None, to: "towns".into() },
        Command::RenameProject { template: "catalogs".into(), from: "catalog".into(), to: "borough".into() },
        Command::RestorePrevious { template: "catalogs".into(), project: None, environment: None },
        Command::ForgetPrevious { template: "catalogs".into(), project: None, environment: None },
        Command::ForgetAllKeys,
        Command::ImportParse {
            template: "catalogs".into(),
            source: ImportSource::Bytes(Source::from_bytes(CSV.as_bytes().to_vec())),
            format: None,
            mapping: None,
            env_pattern: None,
        },
    ];
    for c in commands {
        let what = format!("{c:?}");
        let e = f.run(c).unwrap_err();
        assert_eq!(e.code, FailureCode::VaultLocked, "{what}: {e:?}");
        assert_eq!(files(&f), before, "{what} wrote");
    }
    assert!(f.snap().connections.template("catalogs").is_some());
    assert_eq!(f.count(), 150);
}

/// Security: a file without a header row has data in its first row:
/// the preview hands out no header (the columns are known by number) and its Debug holds
/// no cell of that row.
#[test]
fn a_header_row_of_data_is_never_handed_out() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let p = f.parse_text("keys.csv", "catalog,stage,pk-zq7canary-0001,sk-zq7canary-0001\ncatalog,tst,pk-zq7canary-0002,sk-zq7canary-0002\n");
    assert_eq!(p.headers, Vec::<String>::new());
    assert_eq!(p.rows.len(), 2, "the first record is a row of data");
    assert_eq!(p.rows[0].line, 1);
    assert_eq!(p.mapping.as_ref().map(|m| m.columns.len()), Some(4));
    assert_eq!(p.missing, ["public_key", "secret_key", "project", "env"]);
    assert!(!format!("{p:?}").contains("zq7canary"), "{p:?}");
    // a real header row is handed out
    let p = f.parse_text("named.csv", "project,env,public_key,Secret\ncatalog,stage,pk-12345678,sk-12345678\n");
    assert_eq!(p.headers, ["project", "env", "public_key", "Secret"]);
    assert_eq!(p.missing, ["secret_key"]);
}

/// Security: a file that cannot be read is said so without its path (the message reaches a
/// notification, the app log and dump-state).
#[test]
fn a_file_that_cannot_be_read_is_named_by_no_path() {
    let mut f = Fixture::new(MemoryKeyStore::new(), |_| {});
    let dir = f.d.path().join("zq7folder");
    std::fs::create_dir(&dir).unwrap();
    let e = f.parse(ImportSource::File(dir.clone())).unwrap_err();
    assert_eq!(e.message, "That is a folder, not a file.");
    let e = f.parse(ImportSource::File(f.d.path().join("zq7missing.csv"))).unwrap_err();
    assert_eq!(e.message, "The file does not exist.");
    assert!(!e.message.contains("zq7"));
}
