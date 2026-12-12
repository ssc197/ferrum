//! End-to-end scenarios shared by the Linux tests (`ferrum-server/tests/e2e.rs`: server as a
//! child process over pipes) and the Windows tests (`ferrum-remote/tests/wsl_boundary.rs`:
//! through `wsl.exe`). They only use the client API; files inside the distro are created
//! through the server itself (documents, file operations, or a short `/bin/sh -c` run in a
//! remote terminal), inside a temp dir the server made and removes.
#![allow(dead_code)]

use crossbeam_channel::{Receiver, unbounded};
use ferrum_remote::msg_types::*;
use ferrum_remote::*;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Env {
    pub conn: Connection,
    pub rx: Receiver<()>,
    pub waker: Waker,
    pub tmp: RemotePath,
    /// Linux path of the fake language server, when available.
    pub fake_lsp: Option<String>,
    pub info: ServerInfo,
    pub env: EnvInfo,
}

pub fn waker() -> (Waker, Receiver<()>) {
    let (tx, rx) = unbounded();
    (Arc::new(move || {
        let _ = tx.send(());
    }), rx)
}

pub fn rp(s: &str) -> RemotePath {
    RemotePath::parse(s).unwrap()
}

impl Env {
    pub fn new(spec: SpawnSpec, fake_lsp: Option<String>) -> Env {
        let (waker, rx) = waker();
        let conn = Connection::spawn(spec, waker.clone()).expect("spawn server");
        let t = Instant::now();
        let info = loop {
            let mut got = None;
            for e in conn.poll() {
                match e {
                    ConnEvent::Connected(i) => got = Some(i),
                    ConnEvent::Disconnected { reason } => panic!("server failed to start: {reason}"),
                    _ => {}
                }
            }
            if let Some(i) = got {
                break i;
            }
            assert!(t.elapsed() < Duration::from_secs(60), "no handshake");
            let _ = rx.recv_timeout(Duration::from_millis(50));
        };
        let id = conn.next_id();
        let env = match conn.call_blocking(id, Msg::EnvQuery(EnvQuery { id }), Duration::from_secs(20)) {
            Msg::EnvInfo(e) => e,
            other => panic!("env: {other:?}"),
        };
        let id = conn.next_id();
        let tmp = match conn.call_blocking(id, Msg::MkTemp(MkTemp { id, prefix: "e2e".into() }), Duration::from_secs(20)) {
            Msg::Done(d) => d.path.unwrap(),
            other => panic!("mktemp: {other:?}"),
        };
        Env { conn, rx, waker, tmp, fake_lsp, info, env }
    }

    pub fn path(&self, rel: &str) -> RemotePath {
        self.tmp.join_str(rel)
    }

    /// Poll `f` (after each wake, at least every 50 ms) until it yields a value.
    pub fn wait<T>(&self, what: &str, secs: u64, mut f: impl FnMut() -> Option<T>) -> T {
        let t = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(t.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
            let _ = self.rx.recv_timeout(Duration::from_millis(50));
        }
    }

    /// Run `script` with `/bin/sh -c` inside the distro (cwd = the temp dir); wait for exit 0.
    pub fn sh(&self, script: &str) {
        let mut t = RemoteTerminal::spawn(
            &self.conn,
            RemoteTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), script.into()],
                cwd: Some(self.tmp.clone()),
                cols: 120,
                rows: 30,
                ..Default::default()
            },
            self.waker.clone(),
        );
        let code = self.wait(&format!("sh {script:?}"), 120, || {
            t.poll().into_iter().find_map(|e| match e {
                RemoteTermEvent::Exit(c) => Some(c),
                RemoteTermEvent::Failed(m) => panic!("sh failed: {m}"),
                _ => None,
            })
        });
        if code != Some(0) {
            let mut b = ferrum_term::RenderBuf::new();
            t.snapshot(&mut b);
            let screen: Vec<String> = (0..b.rows).map(|r| b.row_text(r)).filter(|l| !l.is_empty()).collect();
            panic!("sh {script:?} exited with {code:?}: {}", screen.join(" | "));
        }
    }

    pub fn save(&self, docs: &mut RemoteDocs, rel: &str, text: &str) -> DiskStamp {
        let rope = ferrum_text::Rope::from_str(text);
        let id = docs.save(&self.path(rel), &rope, ferrum_text::LineEnding::Lf, ferrum_text::Encoding::Utf8, ferrum_text::SaveOptions::new(), true);
        match self.doc_event(docs, id) {
            DocEvent::Saved { stamp, .. } => stamp,
            other => panic!("save {rel}: {other:?}"),
        }
    }

    pub fn doc_event(&self, docs: &mut RemoteDocs, id: u64) -> DocEvent {
        let mut stash: Vec<DocEvent> = Vec::new();
        self.wait("document event", 120, || {
            stash.extend(docs.poll());
            let i = stash.iter().position(|e| e.id() == id)?;
            Some(stash.remove(i))
        })
    }

    pub fn finish(self) {
        let id = self.conn.next_id();
        let _ = self.conn.call_blocking(id, Msg::RemoveTemp(RemoveTemp { id, path: self.tmp.clone() }), Duration::from_secs(20));
        self.conn.shutdown();
    }
}

// ---- scenarios ------------------------------------------------------------------------------

pub fn handshake(env: &Env) {
    assert!(env.info.caps.iter().any(|c| c == "terminal"));
    assert!(env.conn.ping_blocking(16, Duration::from_secs(10)).is_some());
    assert!(env.env.home.is_absolute());
    assert!(!env.env.arch.is_empty());
    assert!(env.tmp.starts_with(&env.env.temp_dir));
    // Path queries.
    let id = env.conn.next_id();
    match env.conn.call_blocking(id, Msg::PathQuery(PathQuery { id, path: env.tmp.clone(), canonicalize: true }), Duration::from_secs(10)) {
        Msg::PathInfo(p) => {
            assert_eq!(p.kind, 2);
            assert!(p.canonical.is_some());
        }
        other => panic!("{other:?}"),
    }
}

pub fn tree_and_ops(env: &Env) {
    env.sh("mkdir -p src/deep sub && echo hi > src/main.rs && echo x > README.md && echo y > .hidden && printf 'target\\n' > .gitignore && mkdir target && : > target/out")
        ;
    let root = env.tmp.clone();
    let mut t = RemoteFileTree::new(&env.conn, root.clone(), Default::default(), env.waker.clone());
    let w = RemoteWatcher::new(&env.conn, env.waker.clone());
    t.set_watcher(w.clone());
    env.wait("root listing", 30, || {
        t.poll();
        (t.visible_rows().len() >= 5).then_some(())
    });
    let names: Vec<String> = t.visible_rows().iter().map(|r| t.entry(r.entry_id).name.clone()).collect();
    // Directories first, natural order.
    assert_eq!(&names[..3], &["src", "sub", "target"], "{names:?}");
    let target = t.entry(t.entry_id(&root.join_str("target")).unwrap()).clone();
    assert!(target.is_ignored, "target/ is gitignored");
    t.expand(&root.join_str("src"));
    env.wait("src listing", 30, || {
        t.poll();
        t.entry_id(&root.join_str("src/main.rs")).map(|_| ())
    });
    // File operations.
    let created = t.create_file(&root.join_str("src/new.txt"));
    let o = env.wait("create", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == created)
    });
    assert_eq!(o.result, Ok(()));
    let renamed = t.rename(&root.join_str("src/new.txt"), "renamed.txt");
    let o = env.wait("rename", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == renamed)
    });
    assert_eq!(o.result, Ok(()));
    env.wait("renamed visible", 30, || {
        t.poll();
        t.entry_id(&root.join_str("src/renamed.txt")).map(|_| ())
    });
    let bad = t.rename(&root.join_str("src/renamed.txt"), "a/b");
    let o = env.wait("bad rename", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == bad)
    });
    assert!(o.result.is_err());
    let copied = t.copy(&root.join_str("src/main.rs"), &root.join_str("sub"));
    let o = env.wait("copy", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == copied)
    });
    assert_eq!(o.result, Ok(()));
    let del = t.delete_permanently(&root.join_str("src/renamed.txt"));
    let o = env.wait("delete", 30, || {
        t.poll();
        t.take_outcomes().into_iter().find(|o| o.id == del)
    });
    assert_eq!(o.result, Ok(()));
    env.wait("deleted gone", 30, || {
        t.poll();
        t.entry_id(&root.join_str("src/renamed.txt")).is_none().then_some(())
    });
    // An external change shows up through the watcher.
    env.sh("echo z > src/external.rs");
    env.wait("watcher event", 30, || {
        let ev = w.poll();
        t.apply_events(&ev);
        t.poll();
        t.entry_id(&root.join_str("src/external.rs")).map(|_| ())
    });
}

pub fn finder(env: &Env) {
    env.sh("mkdir -p f/a/b && : > f/a/b/needle_file.rs && : > f/a/other.txt && : > f/zzz.md");
    let f = RemoteFinder::new(&env.conn, env.path("f"), env.waker.clone());
    env.wait("index", 30, || (!f.is_indexing() && f.file_count() == 3).then_some(()));
    f.set_query("needle");
    let m = env.wait("results", 30, || {
        let (q, r) = f.results_with_query(10);
        (q == "needle" && !r.is_empty()).then_some(r)
    });
    assert_eq!(m[0].rel_path, "a/b/needle_file.rs");
    assert_eq!(m[0].path, env.path("f/a/b/needle_file.rs"));
}

pub fn search_and_replace(env: &Env) {
    env.sh("mkdir -p s && printf 'fn main() {}\\nlet Foo = 1;\\nfoo foobar\\n' > s/a.rs && printf 'nothing\\nfoo\\n' > s/b.txt");
    let q = ferrum_workspace::SearchQuery { pattern: "foo".into(), whole_word: true, ..Default::default() };
    let mut h = RemoteSearch::start(&env.conn, env.path("s"), q.clone(), env.waker.clone());
    let mut files = Vec::new();
    let done = env.wait("search", 30, || {
        let mut d = None;
        for e in h.poll() {
            match e {
                RemoteSearchEvent::Files(f) => files.extend(f),
                RemoteSearchEvent::Done { total_matches, .. } => d = Some(total_matches),
                RemoteSearchEvent::Error(e) => panic!("{e}"),
            }
        }
        d
    });
    assert_eq!(done, 3, "Foo, foo (a.rs), foo (b.txt)");
    files.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(files.len(), 2);
    let a = &files[0];
    assert_eq!(a.matches[0].line_number, 2);
    assert!(a.stamp.is_some());
    let paths: Vec<RemotePath> = files.iter().map(|f| f.path.clone()).collect();
    let mut r = RemoteSearch::replace_in_files(&env.conn, &q, "bar", &paths, env.waker.clone());
    let out = env.wait("replace", 30, || r.poll()).expect("replace");
    let total: usize = out.iter().map(|o| *o.result.as_ref().unwrap()).sum();
    assert_eq!(total, 3);
    let mut docs = RemoteDocs::new(&env.conn, env.waker.clone());
    let id = docs.load(&env.path("s/a.rs"));
    match env.doc_event(&mut docs, id) {
        DocEvent::Loaded { text, .. } => assert_eq!(text.text, "fn main() {}\nlet bar = 1;\nbar foobar\n"),
        other => panic!("{other:?}"),
    }
}

pub fn documents(env: &Env) {
    let mut docs = RemoteDocs::new(&env.conn, env.waker.clone());
    // UTF-16LE with BOM and CRLF, written by the server's own save path.
    let rope = ferrum_text::Rope::from_str("héllo\nwörld\n");
    let id = docs.save(&env.path("d/u16.txt"), &rope, ferrum_text::LineEnding::Crlf, ferrum_text::Encoding::Utf16Le, ferrum_text::SaveOptions::new(), true);
    let saved = match env.doc_event(&mut docs, id) {
        DocEvent::Saved { stamp, .. } => stamp,
        other => panic!("{other:?}"),
    };
    assert_eq!(saved.len, 2 + 2 * "héllo\r\nwörld\r\n".encode_utf16().count() as u64);
    let id = docs.load(&env.path("d/u16.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::Loaded { text, report, stamp, readonly, .. } => {
            assert_eq!(text.text, "héllo\nwörld\n");
            assert_eq!(text.encoding, ferrum_text::Encoding::Utf16Le);
            assert_eq!(text.line_ending, ferrum_text::LineEnding::Crlf);
            assert!(!text.lossy && !report.mixed_line_endings && !readonly);
            assert_eq!(stamp, saved);
        }
        other => panic!("{other:?}"),
    }
    // Lossy, mixed line endings, binary, missing, directory.
    env.sh("mkdir -p d && printf 'a\\377b\\r\\nc\\n' > d/lossy.txt && printf 'x\\000y' > d/bin.dat && printf 'ro\\n' > d/ro.txt && chmod 444 d/ro.txt");
    let id = docs.load(&env.path("d/lossy.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::Loaded { text, report, .. } => {
            assert!(text.lossy);
            assert!(report.mixed_line_endings);
        }
        other => panic!("{other:?}"),
    }
    for (rel, code) in [("d/bin.dat", code::BINARY), ("d/missing", code::NOT_FOUND), ("d", code::NOT_REGULAR)] {
        let id = docs.load(&env.path(rel));
        match env.doc_event(&mut docs, id) {
            DocEvent::LoadFailed { code: c, message, .. } => assert_eq!(c, code, "{rel}: {message}"),
            other => panic!("{rel}: {other:?}"),
        }
    }
    // Read-only: refused, then overwritten on request (the file stays read-only). Skipped
    // when the distro user is root (root may write anything).
    let id = docs.load(&env.path("d/ro.txt"));
    let ro = match env.doc_event(&mut docs, id) {
        DocEvent::Loaded { readonly, .. } => readonly,
        other => panic!("{other:?}"),
    };
    if env.env.uid != 0 {
        assert!(ro);
        let r = ferrum_text::Rope::from_str("changed\n");
        let id = docs.save(&env.path("d/ro.txt"), &r, ferrum_text::LineEnding::Lf, ferrum_text::Encoding::Utf8, ferrum_text::SaveOptions::new(), false);
        assert!(matches!(env.doc_event(&mut docs, id), DocEvent::SaveFailed { failure: SaveFailure::ReadOnly, .. }));
        let id = docs.save(&env.path("d/ro.txt"), &r, ferrum_text::LineEnding::Lf, ferrum_text::Encoding::Utf8, ferrum_text::SaveOptions::new().with_overwrite_readonly(true), false);
        assert!(matches!(env.doc_event(&mut docs, id), DocEvent::Saved { .. }));
    }
    // Conflict detection: an external write changes the stamp the client holds.
    let before = env.save(&mut docs, "d/conflict.txt", "mine\n");
    env.sh("printf 'theirs, longer\\n' > d/conflict.txt");
    let id = docs.stat(&env.path("d/conflict.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::Stat { stamp: Some(now), .. } => assert_ne!(now, before),
        other => panic!("{other:?}"),
    }
}

/// Protocol 3 documents: canonical path + server-side identity on load, the two-phase save
/// (commit and abort), LSP resource operations contained in their roots.
pub fn documents_two_phase(env: &Env) {
    use std::sync::atomic::{AtomicBool, Ordering};
    for cap in ["doc-identity", "save-two-phase", "resource-ops", "git-init", "lsp-limits", "lsp-trust-roots"] {
        assert!(env.conn.server_has(cap), "capability {cap}");
    }
    let mut docs = RemoteDocs::new(&env.conn, env.waker.clone());
    env.sh("mkdir -p t2/real && printf 'one\\r\\ntwo\\r\\n' > t2/real/a.txt && ln -s real t2/link");
    let raw = b"one\r\ntwo\r\n";
    let id = docs.load_raw(&env.path("t2/link/a.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::LoadedRaw { bytes, canonical, ident, .. } => {
            assert_eq!(bytes, raw);
            assert!(canonical.as_ref().is_some_and(|c| c.as_bytes().ends_with(b"t2/real/a.txt")), "{canonical:?}");
            assert_eq!(ident, Some((raw.len() as u64, ferrum_text::hash::hash128(raw))));
        }
        other => panic!("{other:?}"),
    }
    // Two-phase commit: the gate sees exactly the identity of the bytes that become the file.
    let rope = ferrum_text::Rope::from_str("uno\ndos\n");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let s2 = seen.clone();
    let id = docs.save_gated(
        &env.path("t2/real/a.txt"),
        &rope,
        ferrum_text::LineEnding::Crlf,
        ferrum_text::Encoding::Utf8,
        ferrum_text::SaveOptions::new(),
        false,
        Box::new(move |w| {
            *s2.lock().unwrap() = Some(*w);
            true
        }),
    );
    assert!(matches!(env.doc_event(&mut docs, id), DocEvent::Saved { .. }));
    let want = b"uno\r\ndos\r\n";
    let w = seen.lock().unwrap().expect("gate called");
    assert_eq!((w.len, w.hash), (want.len() as u64, ferrum_text::hash::hash128(want)));
    let id = docs.load_raw(&env.path("t2/real/a.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::LoadedRaw { bytes, .. } => assert_eq!(bytes, want),
        other => panic!("{other:?}"),
    }
    // Abort: the file is untouched and no temp file stays behind.
    let called = Arc::new(AtomicBool::new(false));
    let c2 = called.clone();
    let id = docs.save_gated(
        &env.path("t2/real/a.txt"),
        &ferrum_text::Rope::from_str("never\n"),
        ferrum_text::LineEnding::Lf,
        ferrum_text::Encoding::Utf8,
        ferrum_text::SaveOptions::new(),
        false,
        Box::new(move |_| {
            c2.store(true, Ordering::SeqCst);
            false
        }),
    );
    match env.doc_event(&mut docs, id) {
        DocEvent::SaveFailed { committed: false, .. } => {}
        other => panic!("{other:?}"),
    }
    assert!(called.load(Ordering::SeqCst));
    env.sh("test \"$(cat t2/real/a.txt)\" = \"$(printf 'uno\\r\\ndos\\r')\" && test -z \"$(ls -A t2/real | grep ferrum-save)\"");
    // Resource operations: contained in their roots, deletes to the trash.
    let root = env.path("t2");
    let id = docs.resource_op(&RemoteResourceOp::Create { path: env.path("t2/new.txt"), overwrite: false, ignore_if_exists: false }, std::slice::from_ref(&root));
    assert!(matches!(env.doc_event(&mut docs, id), DocEvent::ResourceOpDone { result: Ok(ResourceApplied::Created(_)), .. }));
    let id = docs.resource_op(
        &RemoteResourceOp::Rename { from: env.path("t2/new.txt"), to: env.path("t2/renamed.txt"), overwrite: false, ignore_if_exists: false },
        std::slice::from_ref(&root),
    );
    assert!(matches!(env.doc_event(&mut docs, id), DocEvent::ResourceOpDone { result: Ok(ResourceApplied::Renamed { .. }), .. }));
    let id = docs.resource_op(&RemoteResourceOp::Create { path: env.path("outside.txt"), overwrite: false, ignore_if_exists: false }, std::slice::from_ref(&root));
    match env.doc_event(&mut docs, id) {
        DocEvent::ResourceOpDone { result: Err(e), .. } => assert!(!e.is_empty()),
        other => panic!("an operation outside the roots ran: {other:?}"),
    }
    env.sh("test -f t2/renamed.txt && test ! -e t2/new.txt && test ! -e outside.txt");
}

pub fn git(env: &Env) {
    let has_git = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| env.sh("command -v git >/dev/null"))).is_ok();
    if !has_git {
        eprintln!("git not installed in the distro: skipping the git scenario");
        return;
    }
    env.sh("mkdir -p g && cd g && git init -q -b main . && git config user.email t@example.com && git config user.name T && echo one > a.txt && git add a.txt && git commit -q -m init && echo two >> a.txt && echo new > b.txt");
    let mut g = RemoteGit::new(&env.conn, env.path("g"), env.waker.clone(), true);
    let st = env.wait("git state", 30, || {
        g.poll();
        g.state().filter(|s| s.statuses.len() == 2).cloned()
    });
    assert_eq!(st.branch.name.as_deref(), Some("main"));
    let a = st.status_of(&env.path("g/a.txt")).unwrap();
    assert_eq!(a.kind, ferrum_workspace::GitStatusKind::Modified);
    let b = st.status_of(&env.path("g/b.txt")).unwrap();
    assert_eq!(b.kind, ferrum_workspace::GitStatusKind::Untracked);
    g.head_content(&env.path("g/a.txt"));
    let head = env.wait("head", 30, || {
        g.poll().into_iter().find_map(|e| match e {
            RemoteGitEvent::HeadContent { content, .. } => Some(content),
            _ => None,
        })
    });
    assert_eq!(head.as_deref(), Some("one\n"));
    g.stage(vec![env.path("g/a.txt"), env.path("g/b.txt")]);
    env.wait("stage", 30, || {
        g.poll().into_iter().find_map(|e| match e {
            RemoteGitEvent::OpDone { result, .. } => {
                result.expect("git op");
                Some(())
            },
            _ => None,
        })
    });
    g.commit("second");
    env.wait("commit", 30, || {
        g.poll().into_iter().find_map(|e| match e {
            RemoteGitEvent::OpDone { result, .. } => {
                result.expect("git op");
                Some(())
            },
            _ => None,
        })
    });
    g.refresh();
    env.wait("clean", 30, || {
        g.poll();
        g.state().filter(|s| s.statuses.is_empty()).map(|_| ())
    });
    g.list_branches();
    let br = env.wait("branches", 30, || {
        g.poll().into_iter().find_map(|e| match e {
            RemoteGitEvent::Branches(b) => Some(b),
            _ => None,
        })
    });
    assert!(br.iter().any(|b| b.name == "main" && b.is_current));
}

pub fn lsp(env: &Env) {
    let Some(fake) = env.fake_lsp.clone() else {
        eprintln!("no fake language server: skipping the LSP scenario");
        return;
    };
    let mut l = RemoteLsp::new(&env.conn, env.waker.clone());
    let cfg = ferrum_lsp::ServerConfig { command: fake, language_ids: vec!["fake".into()], ..Default::default() };
    l.set_configs(vec![cfg]);
    let root = env.path("");
    // Server-side trust gate: a root the client did not mark trusted gets no server, even
    // when the client asks for one (a confused client cannot be talked into it).
    l.set_trust(&[], &[]);
    let uri0: ferrum_lsp::lsp_types::Uri = env.path("untrusted.fake").to_file_uri().parse().unwrap();
    l.did_open(&root, &uri0, "fake", 1, "x").expect("configured");
    let why = env.wait("refused for an untrusted root", 30, || {
        l.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::ServerRefused { reason, .. } => Some(reason),
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. } => panic!("started for an untrusted root"),
            _ => None,
        })
    });
    assert!(why.contains("not trusted"), "{why}");
    l.did_close(&uri0);
    l.set_trust(std::slice::from_ref(&root), &[]);
    let uri: ferrum_lsp::lsp_types::Uri = env.path("x.fake").to_file_uri().parse().unwrap();
    let key = l.did_open(&root, &uri, "fake", 1, "hello").expect("configured");
    env.wait("initialized", 30, || {
        l.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Initialized { .. }, .. } => Some(()),
            RemoteManagerEvent::ServerRefused { reason, .. } => panic!("refused: {reason}"),
            _ => None,
        })
    });
    assert!(l.capabilities(&key).is_some());
    let id = l.request_raw(&key, "fake/echo", serde_json::json!({"x": 1}));
    let r = env.wait("echo", 30, || {
        l.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Response { id: rid, result, .. }, .. } if rid == id => Some(result),
            _ => None,
        })
    });
    assert_eq!(r.unwrap(), serde_json::json!({"x": 1}));
    // Incremental sync: the change reaches the server.
    l.did_change(&uri, 2, vec![ferrum_lsp::client::range_change(ferrum_lsp::lsp_types::Range::default(), "X")], || unreachable!("incremental"));
    let id = l.request_raw(&key, "fake/received", serde_json::Value::Null);
    let got = env.wait("received", 30, || {
        l.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Response { id: rid, result, .. }, .. } if rid == id => Some(result),
            _ => None,
        })
    });
    let s = got.unwrap().to_string();
    assert!(s.contains("didChange") && s.contains("\"X\""), "{s}");
    // A request that never answers is cancelled.
    let hang = l.request_raw(&key, "fake/hang", serde_json::Value::Null);
    l.cancel(hang);
    let r = env.wait("cancelled", 30, || {
        l.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Response { id: rid, result, .. }, .. } if rid == hang => Some(result),
            RemoteManagerEvent::Lsp { event: ferrum_lsp::LspEvent::Cancelled { id: rid, .. }, .. } if rid == hang => Some(Err(ferrum_lsp::ResponseError { code: -32800, message: String::new(), data: None })),
            _ => None,
        })
    });
    assert!(r.is_err());
    // A relative command is refused by the server-side policy.
    let mut l2 = RemoteLsp::new(&env.conn, env.waker.clone());
    l2.set_configs(vec![ferrum_lsp::ServerConfig { command: "./evil-server".into(), language_ids: vec!["evil".into()], ..Default::default() }]);
    let uri2: ferrum_lsp::lsp_types::Uri = env.path("y.evil").to_file_uri().parse().unwrap();
    l2.did_open(&root, &uri2, "evil", 1, "");
    env.wait("refused", 30, || {
        l2.poll().into_iter().find_map(|e| match e {
            RemoteManagerEvent::ServerRefused { .. } => Some(()),
            _ => None,
        })
    });
}

pub fn screen(t: &RemoteTerminal) -> Vec<String> {
    let mut b = ferrum_term::RenderBuf::new();
    t.snapshot(&mut b);
    (0..b.rows).map(|r| b.row_text(r)).collect()
}

pub fn terminal(env: &Env) {
    let mut t = RemoteTerminal::spawn(
        &env.conn,
        RemoteTerminalConfig { shell: Some("/bin/sh".into()), cwd: Some(env.tmp.clone()), cols: 80, rows: 24, ..Default::default() },
        env.waker.clone(),
    );
    t.write(b"echo remote-$((40+2))\n");
    env.wait("echo", 30, || {
        t.poll();
        screen(&t).iter().any(|l| l.contains("remote-42")).then_some(())
    });
    let mut buf = ferrum_term::RenderBuf::new();
    assert!(t.snapshot(&mut buf));
    assert!(!t.snapshot(&mut buf), "nothing changed since");
    t.resize(100, 30);
    t.write(b"stty size\n");
    env.wait("resize", 30, || {
        t.poll();
        (t.size() == (100, 30) && screen(&t).iter().any(|l| l.ends_with("30 100"))).then_some(())
    });
    assert!(t.key_input(ferrum_term::TermKey::Char('x'), ferrum_term::TermMods::NONE));
    t.write(b"\nexit 3\n");
    let code = env.wait("exit", 30, || {
        t.poll().into_iter().find_map(|e| match e {
            RemoteTermEvent::Exit(c) => Some(c),
            _ => None,
        })
    });
    assert_eq!(code, Some(3));
}

/// The server dies: one `Disconnected`, proxies report it, pending work fails.
pub fn crash(env: Env, kill: impl FnOnce(&Env)) {
    let mut docs = RemoteDocs::new(&env.conn, env.waker.clone());
    let tree = RemoteFileTree::new(&env.conn, env.tmp.clone(), Default::default(), env.waker.clone());
    kill(&env);
    let reason = env.wait("disconnect", 30, || {
        env.conn.poll().into_iter().find_map(|e| match e {
            ConnEvent::Disconnected { reason } => Some(reason),
            _ => None,
        })
    });
    assert!(!reason.is_empty());
    assert!(env.conn.poll().is_empty(), "reported once");
    assert!(tree.dead().is_some());
    let id = docs.load(&env.path("x"));
    match env.doc_event(&mut docs, id) {
        DocEvent::LoadFailed { code, .. } => assert_eq!(code, code::DISCONNECTED),
        other => panic!("{other:?}"),
    }
    // A clean reconnect gives a working server again.
    env.conn.reconnect().unwrap();
    let t0 = Instant::now();
    let mut seen = Vec::new();
    loop {
        let evs = env.conn.poll();
        if evs.iter().any(|e| matches!(e, ConnEvent::Connected(_))) {
            break;
        }
        seen.extend(evs);
        assert!(t0.elapsed() < Duration::from_secs(60), "no reconnect: state {:?}, events {seen:?}", env.conn.state());
        let _ = env.rx.recv_timeout(Duration::from_millis(50));
    }
    assert!(env.conn.ping_blocking(1, Duration::from_secs(10)).is_some());
    env.conn.shutdown();
}

// ---- measurements -------------------------------------------------------------------------------

pub struct Stats {
    pub median: Duration,
    pub p95: Duration,
}

pub fn stats(mut v: Vec<Duration>) -> Stats {
    v.sort();
    Stats { median: v[v.len() / 2], p95: v[(v.len() * 95 / 100).min(v.len() - 1)] }
}

impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "median {:.3} ms, p95 {:.3} ms", self.median.as_secs_f64() * 1e3, self.p95.as_secs_f64() * 1e3)
    }
}

pub struct Report {
    pub ping: Stats,
    pub list_1k: Stats,
    pub open_100k: Stats,
    pub key_echo: Stats,
    pub load_mb_s: f64,
    pub load_mb: u64,
}

/// One-round-trip operations, measured from the client's call to the poll that has the
/// result (wakeups included).
pub fn measure(env: &Env, n: usize, big_mb: u64) -> Report {
    let ping = stats((0..n).map(|_| env.conn.ping_blocking(8, Duration::from_secs(10)).unwrap()).collect());
    // 1k-entry directory.
    env.sh("mkdir -p m/many && cd m/many && i=0; while [ $i -lt 1000 ]; do : > f$i; i=$((i+1)); done");
    let mut tree = RemoteFileTree::new(&env.conn, env.path("m"), Default::default(), env.waker.clone());
    env.wait("m", 30, || {
        tree.poll();
        (!tree.visible_rows().is_empty()).then_some(())
    });
    let many = env.path("m/many");
    let mut lists = Vec::new();
    for _ in 0..n {
        tree.collapse(&many);
        let t = Instant::now();
        tree.expand(&many);
        env.wait("listing", 30, || {
            tree.poll();
            (!tree.is_loading() && tree.visible_rows().len() >= 1001).then_some(())
        });
        lists.push(t.elapsed());
    }
    // 100 KB file.
    let mut docs = RemoteDocs::new(&env.conn, env.waker.clone());
    let text: String = (0..100 * 1024 / 64).map(|i| format!("{i:063}\n")).collect();
    env.save(&mut docs, "m/100k.txt", &text);
    let mut opens = Vec::new();
    for _ in 0..n {
        let t = Instant::now();
        let id = docs.load(&env.path("m/100k.txt"));
        match env.doc_event(&mut docs, id) {
            DocEvent::Loaded { text: l, .. } => assert_eq!(l.text.len(), text.len()),
            other => panic!("{other:?}"),
        }
        opens.push(t.elapsed());
    }
    // Keystroke echo: a key sent, the frame with the echoed char applied.
    let mut term = RemoteTerminal::spawn(
        &env.conn,
        RemoteTerminalConfig { shell: Some("/bin/sh".into()), cwd: Some(env.tmp.clone()), cols: 80, rows: 24, ..Default::default() },
        env.waker.clone(),
    );
    term.write(b"stty -icanon; PS1='$ '; echo rea''dy\n");
    let t0 = Instant::now();
    env.wait("term ready", 30, || {
        term.poll();
        if t0.elapsed() > Duration::from_secs(25) {
            eprintln!("screen: {:?}", screen(&term));
        }
        screen(&term).iter().any(|l| l.ends_with("ready")).then_some(())
    });
    let mut echoes = Vec::new();
    let letters = b"abcdefghijklmnopqrstuvwxyz";
    for i in 0..n {
        let ch = letters[i % letters.len()] as char;
        let before = screen(&term).concat().matches(ch).count();
        // Typing pace (the terminal coalesces output wakes to <= 120 Hz: back-to-back keys
        // would measure that limiter, not the round trip).
        std::thread::sleep(Duration::from_millis(30));
        let t = Instant::now();
        term.key_input(ferrum_term::TermKey::Char(ch), ferrum_term::TermMods::NONE);
        env.wait("echo", 30, || {
            term.poll();
            (screen(&term).concat().matches(ch).count() > before).then_some(())
        });
        echoes.push(t.elapsed());
        if i % 60 == 59 {
            term.write(b"\x15");
            term.write(b"\x0c");
        }
    }
    // Throughput: one large file.
    let big = big_mb * 1024 * 1024;
    env.sh(&format!("head -c {big} /dev/zero | tr '\\000' 'a' > m/big.txt"));
    let t = Instant::now();
    let id = docs.load(&env.path("m/big.txt"));
    match env.doc_event(&mut docs, id) {
        DocEvent::Loaded { text, .. } => assert_eq!(text.text.len() as u64, big),
        other => panic!("{other:?}"),
    }
    let secs = t.elapsed().as_secs_f64();
    Report { ping, list_1k: stats(lists), open_100k: stats(opens), key_echo: stats(echoes), load_mb_s: big_mb as f64 / secs, load_mb: big_mb }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "ping:            {}", self.ping)?;
        writeln!(f, "list 1k dir:     {}", self.list_1k)?;
        writeln!(f, "open 100 KB:     {}", self.open_100k)?;
        writeln!(f, "key echo:        {}", self.key_echo)?;
        write!(f, "load {} MB:     {:.0} MB/s (incl. decode)", self.load_mb, self.load_mb_s)
    }
}
