//! The import parsers, the masked preview, one
//! vault write, rotation, and no secret anywhere but `vault.bin`.

use std::path::Path;

use base64::Engine as _;
use ferrum_vault::import::*;
use ferrum_vault::keystore::MemoryKeyStore;
use ferrum_vault::model::*;
use ferrum_vault::secret::{SecretId, SecretSource};
use ferrum_vault::store::VaultDir;
use ferrum_vault::vault_file::{NewKey, Unlock, VaultFile};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/catalogs-keys.csv");

fn loremapi() -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "loremapi", "description": "Prompt management", "base_url": "https://cloud.loremapi.example",
        "has_projects": true,
        "environments": [{"name": "stage", "reads": "allow"}, {"name": "tst", "reads": "allow"}, {"name": "prod", "protected": true}],
        "auth": {"scheme": "basic", "username": "public_key", "password": "secret_key"},
        "vars": ["region"]
    }))
    .unwrap()
}

fn stripe() -> Template {
    serde_json::from_value(serde_json::json!({
        "name": "stripe", "base_url": "https://api.stripe.com",
        "environments": [{"name": "test"}, {"name": "live", "protected": true}],
        "auth": {"scheme": "bearer", "token": "secret_key"}
    }))
    .unwrap()
}

fn model() -> Connections {
    let mut c = Connections::default();
    c.add_template(loremapi()).unwrap();
    c.add_template(stripe()).unwrap();
    c
}

fn src(s: &str) -> Source {
    Source::from_bytes(s.as_bytes().to_vec())
}

fn r(s: &str) -> Reference {
    Reference::parse(s).unwrap()
}

fn sid(reference: &str, field: &str) -> SecretId {
    SecretId::conn(&r(reference), field)
}

struct Env {
    _d: tempfile::TempDir,
    config: std::path::PathBuf,
    dir: VaultDir,
    ks: MemoryKeyStore,
}

fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    let config = d.path().join("config");
    let dir = VaultDir::open(&config, &ferrum_vault::keystore::MemoryKeyStore::new()).unwrap();
    Env { _d: d, config, dir, ks: MemoryKeyStore::new() }
}

fn csv_rows(t: &Template, text: &str) -> Vec<Row> {
    let table = parse_delimited(&src(text), b',').unwrap();
    let m = propose_mapping(t, &table.headers);
    rows_from_table(t, &table, &m)
}

#[test]
fn detect_formats() {
    assert_eq!(detect(Some("keys.csv"), &src("a,b\n1,2")), Format::Csv);
    assert_eq!(detect(Some("keys.tsv"), &src("a\tb\n1\t2")), Format::Tsv);
    assert_eq!(detect(None, &src("a\tb\n1\t2")), Format::Tsv);
    assert_eq!(detect(None, &src("project,env\n")), Format::Csv);
    assert_eq!(detect(Some("x.json"), &src("[]")), Format::Json);
    assert_eq!(detect(None, &src("  {\"a\": {}}")), Format::Json);
    assert_eq!(detect(Some(".env"), &src("A=1")), Format::Env);
    assert_eq!(detect(None, &src("# comment\nexport LOREMAPI_A=1\nB=2\n")), Format::Env);
}

#[test]
fn csv_quoting_and_line_endings() {
    let t = parse_delimited(&src("\u{feff}a,b,c\r\n\"x, y\",\"he said \"\"hi\"\"\",\"multi\nline\"\r\n\r\n1,2,3\n"), b',').unwrap();
    assert_eq!(t.headers, vec!["a", "b", "c"]);
    assert_eq!(t.len(), 2);
    assert_eq!(t.cell(0, 0), Some("x, y"));
    assert_eq!(t.cell(0, 1), Some("he said \"hi\""));
    assert_eq!(t.cell(0, 2), Some("multi\nline"));
    assert_eq!(t.line(1), 5);
    assert!(parse_delimited(&src("a,b\n\"open,1\n"), b',').is_err(), "unclosed quote");
    assert!(parse_delimited(&src(""), b',').is_err(), "no header");
    assert!(parse_delimited(&Source::from_bytes(vec![b'a', 0xff, b'\n']), b',').is_err(), "not UTF-8");
}

#[test]
fn mapping_by_name_case_and_separators() {
    let t = loremapi();
    let m = propose_mapping(&t, &["Project".into(), "ENVIRONMENT".into(), "Public-Key".into(), "SECRET_KEY".into(), "base_url".into(), "var.region".into(), "notes".into()]);
    assert_eq!(
        m.columns,
        vec![
            Column::Project,
            Column::Env,
            Column::Field("public_key".into()),
            Column::Field("secret_key".into()),
            Column::BaseUrl,
            Column::Var("region".into()),
            Column::Ignore
        ]
    );
    assert_eq!(propose_mapping(&t, &["env".into()]).columns, vec![Column::Env]);
    assert_eq!(propose_mapping(&t, &["Title".into()]).columns, vec![Column::Title]);
}

#[test]
fn csv_rows_normalisation_and_errors() {
    let c = model();
    let t = loremapi();
    let text = "project,env,public_key,secret_key,var.region\n\
                Big Catalog,Stage,pk-aaaaaaaa,sk-aaaaaaaa,eu\n\
                catalog_2,TST,pk-bbbbbbbb,sk-bbbbbbbb,\n\
                catalog,dev,pk-cccccccc,sk-cccccccc,\n\
                catalog,prod,pk-dddddddd,,\n\
                catalog,prod,short,sk-eeeeeeee,\n\
                ,stage,pk-ffffffff,sk-ffffffff,\n\
                Big Catalog,stage,pk-gggggggg,sk-gggggggg,\n\
                bad/name,stage,pk-hhhhhhhh,sk-hhhhhhhh,\n";
    let rows = csv_rows(&t, text);
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    let st: Vec<(usize, String, Status)> = p.rows().iter().map(|r| (r.line, r.display.clone(), r.status.clone())).collect();
    assert_eq!(st[0], (2, "big-catalog / stage".into(), Status::New));
    assert_eq!(p.rows()[0].label.as_deref(), Some("Big Catalog"));
    assert_eq!(st[1], (3, "catalog-2 / tst".into(), Status::New));
    // an error row is shown by its line, and its reason repeats no cell
    assert_eq!(st[2].1, "line 4");
    assert!(matches!(&st[2].2, Status::Error(e) if e.contains("not one of loremapi") && !e.contains("dev")), "{:?}", st[2]);
    assert!(matches!(&st[3].2, Status::Error(e) if e.contains("secret_key")), "{:?}", st[3]);
    assert!(matches!(&st[4].2, Status::Error(e) if e.contains("too short")), "{:?}", st[4]);
    assert!(matches!(&st[5].2, Status::Error(e) if e.contains("project")), "{:?}", st[5]);
    assert!(matches!(&st[6].2, Status::Error(e) if e.contains("line 2")), "duplicate: {:?}", st[6]);
    assert!(matches!(&st[7].2, Status::Error(_)), "{:?}", st[7]);
    let s = p.summary();
    assert_eq!((s.total, s.new, s.replace, s.unchanged, s.errors), (8, 2, 0, 0, 6));
    assert_eq!(s.to_string(), "8 key sets: 2 new, 0 replace, 0 unchanged, 6 errors");
    // The preview shows lengths, never values.
    assert_eq!(p.rows()[0].fields_text(), "public_key ••• (11) · secret_key ••• (11)");
    let dbg = format!("{p:?} {:?}", p.rows());
    assert!(!dbg.contains("pk-aaaaaaaa") && !dbg.contains("sk-aaaaaaaa"), "{dbg}");
}

#[test]
fn tsv_rows() {
    let t = loremapi();
    let table = parse_delimited(&src("project\tenv\tpublic_key\tsecret_key\ncatalog\tstage\tpk-12345678\tsk-12345678\n"), b'\t').unwrap();
    let rows = rows_from_table(&t, &table, &propose_mapping(&t, &table.headers));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].secrets["secret_key"].expose(), "sk-12345678");
}

#[test]
fn title_column_with_a_pattern() {
    let t = loremapi();
    let table = parse_delimited(&src("title,username,password\nCatalog TST,pk-12345678,sk-12345678\nBig Catalog stage,pk-87654321,sk-87654321\nnothing,pk-87654321,sk-87654321\n"), b',').unwrap();
    let mut m = propose_mapping(&t, &table.headers);
    assert_eq!(m.columns[0], Column::Title);
    // Password-manager columns mapped by the user.
    m.columns[1] = Column::Field("public_key".into());
    m.columns[2] = Column::Field("secret_key".into());
    m.title_pattern = Some("{project} {env}".into());
    let rows = rows_from_table(&t, &table, &m);
    let p = preview(&model(), &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    assert_eq!(p.rows()[0].display, "catalog / tst");
    assert_eq!(p.rows()[1].display, "big-catalog / stage");
    assert!(matches!(p.rows()[2].status, Status::Error(_)));
}

#[test]
fn json_both_shapes() {
    let t = loremapi();
    let flat = r#"[{"project": "Catalog", "environment": "stage", "public_key": "pk-12345678", "secret_key": "sk-12345678", "base_url": "https://eu.cloud.loremapi.example", "var.region": "eu"},
                   {"project": "billing", "env": "prod", "Public-Key": "pk-87654321", "secret_key": "sk-87654321"}]"#;
    let rows = rows_from_json(&t, &src(flat)).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].base_url.as_deref(), Some("https://eu.cloud.loremapi.example"));
    assert_eq!(rows[0].vars["region"], "eu");
    assert_eq!(rows[1].secrets["public_key"].expose(), "pk-87654321");
    let nested = r#"{"catalog": {"stage": {"public_key": "pk-12345678", "secret_key": "sk-12345678"}, "tst": {"public_key": "pk-22345678", "secret_key": "sk-22345678"}},
                     "billing": {"prod": {"public_key": "pk-32345678", "secret_key": "sk-32345678"}}}"#;
    let rows = rows_from_json(&t, &src(nested)).unwrap();
    let p = preview(&model(), &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    let mut names: Vec<&str> = p.rows().iter().map(|r| r.display.as_str()).collect();
    names.sort();
    assert_eq!(names, vec!["billing / prod", "catalog / stage", "catalog / tst"]);
    assert!(p.rows().iter().all(|r| r.status == Status::New));
    // Without projects the nested shape has two levels.
    let rows = rows_from_json(&stripe(), &src(r#"{"live": {"secret_key": "sk_live_12345678"}}"#)).unwrap();
    let p = preview(&model(), &ferrum_vault::secret::MemorySecrets::default(), "stripe", rows).unwrap();
    assert_eq!(p.rows()[0].display, "live");
    assert_eq!(p.rows()[0].status, Status::New);
    assert!(rows_from_json(&t, &src("[1, 2]")).is_err() || rows_from_json(&t, &src("[1, 2]")).unwrap().iter().all(|r| r.error.is_some()));
    assert!(rows_from_json(&t, &src("{bad")).is_err());
}

#[test]
fn env_files_with_a_pattern() {
    let t = loremapi();
    let text = "# keys\n\
                export LOREMAPI_CATALOG_STAGE_PUBLIC_KEY=pk-12345678\n\
                LOREMAPI_CATALOG_STAGE_SECRET_KEY=\"sk-123 45678\" # trailing\n\
                LOREMAPI_BIG_CATALOG_TST_PUBLIC_KEY='pk-22345678'\n\
                LOREMAPI_BIG_CATALOG_TST_SECRET_KEY=sk-22345678 # comment\n\
                LOREMAPI_CATALOG_DEV_PUBLIC_KEY=pk-32345678\n\
                OTHER_THING=whatever\n";
    let entries = env_entries(&src(text)).unwrap();
    assert_eq!(entries.len(), 6);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(propose_env_pattern(&t, &names).as_deref(), Some("LOREMAPI_{PROJECT}_{ENV}_{FIELD}"));
    let rows = rows_from_env(&t, &entries, "LOREMAPI_{PROJECT}_{ENV}_{FIELD}").unwrap();
    let p = preview(&model(), &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    let got: Vec<(String, Status)> = p.rows().iter().map(|r| (r.display.clone(), r.status.clone())).collect();
    assert_eq!(got[0], ("catalog / stage".into(), Status::New));
    assert_eq!(got[1], ("big-catalog / tst".into(), Status::New));
    assert!(matches!(&got[2].1, Status::Error(e) if e.contains("dev")), "{got:?}");
    assert_eq!(got.len(), 3, "OTHER_THING is not a key: {got:?}");
    assert_eq!(p.secret(&r("loremapi/catalog/stage"), "secret_key").unwrap().expose(), "sk-123 45678");
    // A pattern without {FIELD} or {ENV} is refused.
    assert!(rows_from_env(&t, &entries, "LOREMAPI_{PROJECT}_{ENV}").is_err());
    assert!(rows_from_env(&t, &entries, "LOREMAPI_{PROJECT}_{FIELD}").is_err());
    // The other order.
    let text2 = "EX_STAGE_CATALOG_PUBLIC_KEY=pk-12345678\nEX_STAGE_CATALOG_SECRET_KEY=sk-12345678\nEX_TST_BILLING_PUBLIC_KEY=pk-12345678\nEX_TST_BILLING_SECRET_KEY=sk-12345678\n";
    let e2 = env_entries(&src(text2)).unwrap();
    let n2: Vec<&str> = e2.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(propose_env_pattern(&t, &n2).as_deref(), Some("EX_{ENV}_{PROJECT}_{FIELD}"));
    // No projects.
    let e3 = env_entries(&src("STRIPE_LIVE_SECRET_KEY=sk_live_12345678\nSTRIPE_TEST_SECRET_KEY=sk_test_12345678\n")).unwrap();
    let n3: Vec<&str> = e3.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(propose_env_pattern(&stripe(), &n3).as_deref(), Some("STRIPE_{ENV}_{FIELD}"));
    let rows = rows_from_env(&stripe(), &e3, "STRIPE_{ENV}_{FIELD}").unwrap();
    assert_eq!(rows.len(), 2);
}

fn canary_free(dir: &Path, needles: &[Vec<u8>]) {
    for e in walk(dir) {
        let b = std::fs::read(&e).unwrap();
        for n in needles {
            assert!(!b.windows(n.len()).any(|w| w == &n[..]), "{} holds {:?}", e.display(), String::from_utf8_lossy(n));
        }
    }
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[test]
fn import_150_rows_in_one_vault_write_and_no_secret_outside_the_vault() {
    let e = env();
    let mut conns = model();
    let mut vault = VaultFile::create(e.dir.root(), NewKey::KeyStore(&e.ks)).unwrap();
    let writes_before = vault.writes();
    let source = Source::read_file(Path::new(FIXTURE)).unwrap();
    assert_eq!(detect(Some(FIXTURE), &source), Format::Csv);
    let table = parse_delimited(&source, b',').unwrap();
    let rows = rows_from_table(&loremapi(), &table, &propose_mapping(&loremapi(), &table.headers));
    drop(source);
    let p = preview(&conns, &vault, "loremapi", rows).unwrap();
    assert_eq!(p.summary().to_string(), "150 key sets: 150 new, 0 replace, 0 unchanged, 0 errors");
    let report = apply(p, &mut conns, &mut vault, "2026-12-01").unwrap();
    assert_eq!((report.new, report.replaced, report.unchanged, report.errors), (150, 0, 0, 0));
    assert_eq!(vault.writes() - writes_before, 1, "one vault write");
    assert_eq!(conns.instances_of("loremapi").count(), 150);
    e.dir.save_connections(&conns).unwrap();
    let i = conns.instance(&r("loremapi/catalog/tst")).unwrap();
    assert_eq!(i.label.as_deref(), Some("Catalog"));
    assert_eq!(i.fields_set["secret_key"], FieldInfo { len: "sk-ex-catalog-tst-canary-7136".len(), changed: "2026-12-01".into() });
    assert_eq!(vault.get(&sid("loremapi/project-50/prod", "secret_key")).unwrap().expose(), "sk-ex-project-50-prod-canary-2929");
    assert_eq!(vault.len(), 300);

    // No secret, in plain or base64, in any file under the config directory.
    let needles = vec![
        b"canary".to_vec(),
        b"pk-ex-catalog-stage-5714".to_vec(),
        base64::engine::general_purpose::STANDARD.encode("sk-ex-catalog-stage-canary-5714").into_bytes(),
    ];
    canary_free(&e.config, &needles);
    // Reopening gives the same.
    drop(vault);
    let vault = VaultFile::open(e.dir.root(), Unlock::KeyStore(&e.ks)).unwrap();
    assert_eq!(vault.len(), 300);
    assert_eq!(e.dir.load_connections().unwrap(), conns);
}

#[test]
fn rotation_previous_and_unchanged() {
    let e = env();
    let mut conns = model();
    let mut vault = VaultFile::create(e.dir.root(), NewKey::KeyStore(&e.ks)).unwrap();
    let first = "project,env,public_key,secret_key\ncatalog,stage,pk-11111111,sk-11111111\ncatalog,tst,pk-22222222,sk-22222222\n";
    let p = preview(&conns, &vault, "loremapi", csv_rows(&loremapi(), first)).unwrap();
    apply(p, &mut conns, &mut vault, "2026-12-01").unwrap();
    // Rotate stage, keep tst as it is, add prod.
    let second = "project,env,public_key,secret_key\ncatalog,stage,pk-11111111,sk-99999999\ncatalog,tst,pk-22222222,sk-22222222\ncatalog,prod,pk-33333333,sk-33333333\n";
    let p = preview(&conns, &vault, "loremapi", csv_rows(&loremapi(), second)).unwrap();
    let st: Vec<Status> = p.rows().iter().map(|r| r.status.clone()).collect();
    assert_eq!(st, vec![Status::Replaces, Status::Unchanged, Status::New]);
    assert_eq!(p.summary().to_string(), "3 key sets: 1 new, 1 replace, 1 unchanged, 0 errors");
    let w = vault.writes();
    apply(p, &mut conns, &mut vault, "2026-12-02").unwrap();
    assert_eq!(vault.writes(), w + 1);
    let k = sid("loremapi/catalog/stage", "secret_key");
    assert_eq!(vault.get(&k).unwrap().expose(), "sk-99999999");
    assert_eq!(vault.previous(&k).unwrap().expose(), "sk-11111111");
    assert_eq!(conns.instance(&r("loremapi/catalog/stage")).unwrap().fields_set["secret_key"].changed, "2026-12-02");
    assert_eq!(conns.instance(&r("loremapi/catalog/tst")).unwrap().fields_set["secret_key"].changed, "2026-12-01");

    // Restore Previous Keys for the project.
    let n = restore_previous(&mut conns, &mut vault, "loremapi", Some("catalog"), None, "2026-12-03").unwrap();
    assert_eq!(n, 1, "only the secret key changed, so only it has a previous value");
    assert_eq!(vault.get(&k).unwrap().expose(), "sk-11111111");
    assert_eq!(vault.previous(&k).unwrap().expose(), "sk-99999999");
}

#[test]
fn nothing_to_import_writes_nothing_and_errors_are_skipped() {
    let e = env();
    let mut conns = model();
    let mut vault = VaultFile::create(e.dir.root(), NewKey::KeyStore(&e.ks)).unwrap();
    let text = "project,env,public_key,secret_key\ncatalog,dev,pk-11111111,sk-11111111\n";
    let p = preview(&conns, &vault, "loremapi", csv_rows(&loremapi(), text)).unwrap();
    let w = vault.writes();
    let rep = apply(p, &mut conns, &mut vault, "2026-12-01").unwrap();
    assert_eq!((rep.new, rep.errors), (0, 1));
    assert_eq!(vault.writes(), w);
    assert!(conns.instances.is_empty());
}

#[test]
fn preview_retain_for_test_first() {
    let conns = model();
    let text = "project,env,public_key,secret_key\ncatalog,stage,pk-11111111,sk-11111111\nlegal,stage,pk-22222222,sk-22222222\n";
    let mut p = preview(&conns, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", csv_rows(&loremapi(), text)).unwrap();
    assert_eq!(p.importable().len(), 2);
    // The tester found legal's keys wrong.
    p.retain(|reference| reference.project.as_deref() != Some("legal"));
    assert_eq!(p.importable(), vec![r("loremapi/catalog/stage")]);
    assert_eq!(p.summary().to_string(), "2 key sets: 1 new, 0 replace, 0 unchanged, 1 errors");
}

#[test]
fn source_limits_and_debug() {
    let d = tempfile::tempdir().unwrap();
    let big = d.path().join("big.csv");
    std::fs::write(&big, vec![b'a'; 8 * 1024 * 1024 + 1]).unwrap();
    assert!(Source::read_file(&big).is_err());
    let s = src("project,env,public_key,secret_key\ncatalog,stage,pk-canary-1,sk-canary-1\n");
    let table = parse_delimited(&s, b',').unwrap();
    let rows = rows_from_table(&loremapi(), &table, &propose_mapping(&loremapi(), &table.headers));
    let all = format!("{s:?} {table:?} {rows:?}");
    assert!(!all.contains("canary"), "{all}");
    let entries = env_entries(&src("A_STAGE_TOKEN=tok-canary-12345678\n")).unwrap();
    assert!(!format!("{entries:?}").contains("canary"));
}

#[test]
fn plain_user_name_is_not_a_secret() {
    let mut t = loremapi();
    t.name = "jira".into();
    t.auth = Auth::Basic { username: "email".into(), password: "api_token".into(), username_is_secret: false };
    let mut conns = Connections::default();
    conns.add_template(t.clone()).unwrap();
    let e = env();
    let mut vault = VaultFile::create(e.dir.root(), NewKey::KeyStore(&e.ks)).unwrap();
    let text = "project,env,email,api_token\nops,stage,me@example.com,tok-12345678\n";
    let p = preview(&conns, &vault, "jira", csv_rows(&t, text)).unwrap();
    assert_eq!(p.rows()[0].fields_text(), "email me@example.com · api_token ••• (12)");
    apply(p, &mut conns, &mut vault, "2026-12-01").unwrap();
    let i = conns.instance(&r("jira/ops/stage")).unwrap();
    assert_eq!(i.plain["email"], "me@example.com");
    assert_eq!(vault.len(), 1);
    assert!(vault.secret(&sid("jira/ops/stage", "api_token")).is_some());
}

/// Security: a file without a header row has data in its first row.
/// Such "headers" are recognised (they name no column) and the Debug of the table holds no
/// cell of them.
#[test]
fn a_header_row_of_data_is_recognised_and_never_printed() {
    let t = loremapi();
    let table = parse_delimited(&src("catalog,stage,pk-zq7canary-1,sk-zq7canary-1\ncatalog,tst,pk-zq7canary-2,sk-zq7canary-2\n"), b',').unwrap();
    assert!(!headers_are_names(&t, &table.headers));
    assert!(!format!("{table:?}").contains("zq7canary"), "{table:?}");
    assert!(headers_are_names(&t, &["project".into(), "Secret".into()]));
    let m = propose_mapping(&t, &table.headers);
    assert_eq!(missing_columns(&t, &m, false), ["public_key", "secret_key", "project", "env"]);
    assert_eq!(missing_columns(&t, &propose_mapping(&t, &["project".into(), "env".into(), "public_key".into(), "secret_key".into()]), false), Vec::<String>::new());
    assert_eq!(missing_columns(&t, &propose_mapping(&t, &["public_key".into(), "secret_key".into()]), true), Vec::<String>::new(), "nested JSON gives them");
}

/// Security: a row whose project is not a valid name (here a secret cell with `+`, mapped
/// by mistake) is an error shown by its line, and its reason repeats no cell; nor does the
/// reason of a title that does not match.
#[test]
fn an_invalid_name_or_unmatched_title_is_not_repeated() {
    let c = model();
    let t = loremapi();
    let table = parse_delimited(&src("env,public_key,key\nstage,pk-12345678,sk+zq7canary+0001\ntst,pk-23456789,sk-zq7canary-0002\n"), b',').unwrap();
    let mut m = propose_mapping(&t, &table.headers);
    m.columns[2] = Column::Project;
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows_from_table(&t, &table, &m)).unwrap();
    let shown = format!("{:?}", p.rows().iter().map(|r| (r.display.clone(), r.label.clone(), r.status.clone(), r.fields_text())).collect::<Vec<_>>());
    assert!(!shown.contains("zq7canary"), "{shown}");
    assert_eq!(p.rows()[0].display, "line 2");
    assert!(matches!(&p.rows()[0].status, Status::Error(e) if e.contains("not a valid project name (17 characters)")), "{:?}", p.rows()[0].status);
    // a title that does not match is not repeated either
    let table = parse_delimited(&src("title,public_key,secret_key\nzq7canary-title,pk-12345678,sk-12345678\n"), b',').unwrap();
    let mut m = propose_mapping(&t, &table.headers);
    m.title_pattern = Some("{project} {env}".into());
    let rows = rows_from_table(&t, &table, &m);
    assert!(rows[0].error.as_deref().is_some_and(|e| e.starts_with("the title does not match") && !e.contains("zq7canary")), "{:?}", rows[0].error);
}

/// JSON members are mapped like columns (the keys are the header row).
#[test]
fn json_keys_are_mapped_like_columns() {
    let t = loremapi();
    let text = r#"[{"project": "catalog", "env": "stage", "public_key": "pk-12345678", "Secret": "sk-12345678"}]"#;
    let (shape, m, rows) = json_rows(&t, &src(text), None).unwrap();
    // (in the order the JSON reader keeps them: sorted)
    assert_eq!(shape.keys, ["Secret", "env", "project", "public_key"]);
    assert!(!shape.nested);
    assert_eq!(m.columns[0], Column::Ignore);
    assert_eq!(missing_columns(&t, &m, shape.nested), ["secret_key"]);
    assert!(!rows[0].secrets.contains_key("secret_key"));
    let mut m2 = m.clone();
    m2.columns[0] = Column::Field("secret_key".into());
    let (_, used, rows) = json_rows(&t, &src(text), Some(&m2)).unwrap();
    assert_eq!(used, m2);
    assert_eq!(rows[0].secrets.get("secret_key").map(|v| v.len()), Some(11));
    let (shape, _, _) = json_rows(&t, &src(r#"{"catalog": {"stage": {"public_key": "pk-12345678", "secret_key": "sk-12345678"}}}"#), None).unwrap();
    assert_eq!((shape.keys.clone(), shape.nested), (vec!["public_key".to_string(), "secret_key".to_string()], true));
}

/// A folder or a special file is refused before it is opened (a FIFO would block).
#[test]
fn read_file_refuses_a_folder() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(Source::read_file(d.path()).unwrap_err().kind(), std::io::ErrorKind::IsADirectory);
    assert_eq!(Source::read_file(&d.path().join("missing.csv")).unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

/// Security: a name cell that looks like a key, or that is a secret cell of
/// the same row, is an error row (even when the secret fields are all there and the cell
/// passes the name grammar); its reason names what it is, never the cell.
#[test]
fn a_key_shaped_name_is_an_error_row() {
    let c = model();
    let t = loremapi();
    let uuid = "sk-ex-zq7canary-1b2c3d4e-5f60-7182-93a4-b5c6d7e8f901";
    assert!(check_project_name(uuid).is_ok(), "it passes the name grammar");
    let text = format!("ref,env,public_key,secret_key\n{uuid},stage,pk-12345678,sk-12345678\nsamekey9,tst,pk-23456789,samekey9\n");
    let table = parse_delimited(&src(&text), b',').unwrap();
    let mut m = propose_mapping(&t, &table.headers);
    m.columns[0] = Column::Project;
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows_from_table(&t, &table, &m)).unwrap();
    let shown = format!("{:?} {p:?}", p.rows());
    assert!(!shown.contains("zq7canary") && !shown.contains("samekey9"), "{shown}");
    for (i, line) in [(0, "line 2"), (1, "line 3")] {
        assert_eq!(p.rows()[i].display, line);
        assert_eq!(p.rows()[i].status, Status::Error("the project looks like a key".into()));
    }
    assert!(p.importable().is_empty());
    for k in ["sk-ex-abc", "pk_live_x", "ghp_x", "xoxb-1", "AKIAIOSFODNN7EXAMPLE", "a1b2c3d4e5f6a7b8c9d0e1f2"] {
        assert!(looks_like_key(k), "{k}");
    }
    for k in ["catalog", "big-catalog", "stage", "me@example.com", "catalog-north-east-2026"] {
        assert!(!looks_like_key(k), "{k}");
    }
}

/// A file without a header row keeps its first record, as a row at its line.
#[test]
fn a_header_row_of_data_becomes_the_first_row() {
    let t = loremapi();
    let table = parse_delimited(&src("catalog,stage,pk-12345678,sk-12345678\ncatalog,tst,pk-23456789,sk-23456789\n"), b',').unwrap();
    assert_eq!(table.len(), 1);
    let table = table.header_as_row();
    assert_eq!(table.len(), 2);
    assert_eq!((table.line(0), table.cell(0, 1)), (1, Some("stage")));
    assert!(table.headers.iter().all(String::is_empty) && table.headers.len() == 4);
    assert!(!headers_are_names(&t, &table.headers));
}

/// A JSON row is numbered by its item.
#[test]
fn a_json_error_row_is_shown_by_its_item() {
    let c = model();
    let t = loremapi();
    let rows = rows_from_json(&t, &src(r#"[{"project": "catalog", "env": "dev", "public_key": "pk-12345678", "secret_key": "sk-12345678"}]"#)).unwrap();
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    assert_eq!(p.rows()[0].display, "item 1");
}

/// A plain field holding a key (swapped columns) is an error row, and its
/// value is in no field of the preview, nor in its `Debug`.
#[test]
fn an_error_row_carries_no_plain_value() {
    let mut t = loremapi();
    t.name = "jira".into();
    t.auth = Auth::Basic { username: "email".into(), password: "api_token".into(), username_is_secret: false };
    let mut c = Connections::default();
    c.add_template(t.clone()).unwrap();
    let key = "sk-ex-zq7canary-1b2c3d4e-5f60-7182-93a4-b5c6d7e8f901";
    let text = format!("project,env,email,api_token\nops,stage,{key},tok-12345678\n");
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "jira", csv_rows(&t, &text)).unwrap();
    assert_eq!(p.rows()[0].status, Status::Error("email looks like a key".into()));
    let shown = format!("{p:?} {:?} {}", p.rows(), p.rows()[0].fields_text());
    assert!(!shown.contains("zq7canary"), "{shown}");
    assert!(p.rows()[0].fields.iter().all(|f| !matches!(f, FieldShown::Plain { .. })));
}

/// A key mapped to a `var.<name>` column is an error row too.
#[test]
fn a_key_in_a_var_column_is_an_error_row() {
    let c = model();
    let t = loremapi();
    let key = "sk-ex-zq7canary-1b2c3d4e-5f60-7182-93a4-b5c6d7e8f901";
    let text = format!("project,env,public_key,secret_key,region\ncatalog,stage,pk-12345678,sk-12345678,{key}\n");
    let table = parse_delimited(&src(&text), b',').unwrap();
    let mut m = propose_mapping(&t, &table.headers);
    m.columns[4] = Column::Var("region".into());
    let rows = rows_from_table(&t, &table, &m);
    assert_eq!(rows[0].vars.len(), 1);
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    assert_eq!(p.rows()[0].status, Status::Error("region looks like a key".into()));
    assert!(p.importable().is_empty());
    let shown = format!("{p:?} {:?}", p.rows());
    assert!(!shown.contains("zq7canary"), "{shown}");
}

/// A JSON member whose NAME is a key (a token map) and whose value is
/// not a string is an error row that does not repeat the name, in the row, the preview or
/// its `Debug`.
#[test]
fn a_member_named_like_a_key_is_not_repeated() {
    let c = model();
    let t = loremapi();
    let text = r#"[{"project": "catalog", "env": "stage", "public_key": "pk-12345678", "secret_key": "sk-12345678", "sk_live_ZQ7CANARYabcdefABCDEF0123456789": true}]"#;
    let rows = rows_from_json(&t, &src(text)).unwrap();
    let e = rows[0].error.clone().expect("an error row");
    assert!(!e.to_ascii_lowercase().contains("zq7canary"), "{e}");
    assert_eq!(e, "a value is not a string");
    let p = preview(&c, &ferrum_vault::secret::MemorySecrets::default(), "loremapi", rows).unwrap();
    let shown = format!("{:?} {p:?}", p.rows());
    assert!(!shown.to_ascii_lowercase().contains("zq7canary"), "{shown}");
}
