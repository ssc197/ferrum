//! The Agent Mode launchers: `ferrum --agent` is the
//! command every launcher runs; the Windows MSI has a "Ferrum Agent" Start-menu shortcut
//! (and the desktop one under `DESKTOPSHORTCUT=1`); the Linux packages carry
//! `ferrum-agent.desktop` and an "Agent Mode" action on `ferrum.desktop`, installed,
//! rewritten and removed by the same steps as `ferrum.desktop`.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn ferrum(args: &[&str]) -> (i32, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrum"));
    cmd.args(args)
        .env("FERRUM_CONFIG_DIR", dir.path().join("cfg"))
        .env("FERRUM_STATE_DIR", dir.path().join("state"))
        .env("HOME", dir.path().join("home"))
        .env("FERRUM_LOG", "warn");
    let o = common::output(&mut cmd);
    (o.status.code().unwrap_or(-1), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

#[test]
fn the_command_line_names_agent_and_ide() {
    // `--help` is a real flag: exit 0 and the help text, which names both modes
    let (code, out) = ferrum(&["--agent", "--help"]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("--agent | --ide"), "the help lists the modes: {out}");
    // a malformed flag value is still a usage error, exit 2, and its usage line lists the modes
    // (an unknown flag is taken as a path, so it is not a usage error)
    let (code, out) = ferrum(&["--size", "nope"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("[--agent | --ide]"), "the usage error lists the modes: {out}");
    let (code, out) = ferrum(&["--agent", "--ide"]);
    assert_eq!(code, 2, "{out}");
    assert!(out.contains("--agent and --ide cannot be used together"), "{out}");
}

/// What the shortcuts run, headless: `--agent` gives an Agent Mode window, `--ide` the IDE.
#[test]
fn the_launcher_arguments_choose_the_window_mode() {
    for (arg, want) in [("--agent", "agent"), ("--ide", "ide")] {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = dir.path().join("st.json");
        let script = dir.path().join("s.txt");
        std::fs::write(&script, format!("settle\ndump-state {}\n", out.display())).unwrap();
        let script = script.to_string_lossy().into_owned();
        let (code, log) = ferrum(&["--no-render", "--script", &script, arg]);
        assert_eq!(code, 0, "{arg}: {log}");
        let st: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
        assert_eq!(st["mode"], want, "{arg}");
    }
}

/// Element nesting of an XML document (comments, declarations and quoted attribute values
/// skipped): `Err` on a tag that is not closed or closed out of order.
fn xml_well_formed(s: &str) -> Result<(), String> {
    let mut stack: Vec<String> = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        rest = &rest[i..];
        if let Some(r) = rest.strip_prefix("<!--") {
            let end = r.find("-->").ok_or("unclosed comment")?;
            rest = &r[end + 3..];
            continue;
        }
        if rest.starts_with("<?") {
            let end = rest.find("?>").ok_or("unclosed declaration")?;
            rest = &rest[end + 2..];
            continue;
        }
        // the tag's end: the first '>' outside quotes
        let (mut q, mut end) = (None, None);
        for (k, c) in rest.char_indices().skip(1) {
            match (q, c) {
                (None, '"' | '\'') => q = Some(c),
                (Some(x), c) if c == x => q = None,
                (None, '<') => return Err(format!("'<' inside a tag: {}", &rest[..k.min(80)])),
                (None, '>') => {
                    end = Some(k);
                    break;
                }
                _ => {}
            }
        }
        let end = end.ok_or("unclosed tag")?;
        let tag = &rest[1..end];
        if let Some(name) = tag.strip_prefix('/') {
            let open = stack.pop().ok_or_else(|| format!("</{name}> without an open tag"))?;
            if open != name.trim() {
                return Err(format!("<{open}> closed by </{name}>"));
            }
        } else if !tag.ends_with('/') {
            stack.push(tag.split_whitespace().next().unwrap_or("").to_string());
        }
        rest = &rest[end + 1..];
    }
    if stack.is_empty() { Ok(()) } else { Err(format!("unclosed: {stack:?}")) }
}

/// The `<Component Id="id" ...>...</Component>` element of the .wxs.
fn component<'a>(wxs: &'a str, id: &str) -> &'a str {
    let start = wxs.find(&format!("<Component Id=\"{id}\"")).unwrap_or_else(|| panic!("no component {id}"));
    let end = wxs[start..].find("</Component>").expect("closed") + start;
    &wxs[start..end]
}

#[test]
fn the_msi_has_the_ferrum_agent_shortcuts() {
    let wxs = std::fs::read_to_string(repo().join("packaging/windows/ferrum.wxs")).unwrap();
    xml_well_formed(&wxs).unwrap_or_else(|e| panic!("ferrum.wxs is not well-formed XML: {e}"));
    if let Ok(o) = Command::new("xmllint").arg("--noout").arg(repo().join("packaging/windows/ferrum.wxs")).output() {
        assert!(o.status.success(), "xmllint: {}", String::from_utf8_lossy(&o.stderr));
    }
    for (comp, id) in [("StartMenu", "FerrumAgentShortcut"), ("DesktopShortcutC", "FerrumAgentDesktopShortcut")] {
        let c = component(&wxs, comp);
        let line = c.lines().find(|l| l.contains(&format!("Id=\"{id}\""))).unwrap_or_else(|| panic!("{id} missing in {comp}:\n{c}"));
        for want in ["Name=\"Ferrum Agent\"", "Target=\"[INSTALLFOLDER]ferrum.exe\"", "Arguments=\"--agent\"", "Icon=\"FerrumIcon\"", "WorkingDirectory=\"INSTALLFOLDER\""] {
            assert!(line.contains(want), "{id}: {want} missing: {line}");
        }
        // the IDE shortcut stays as it was: no arguments
        let ide = c.lines().find(|l| l.contains("<Shortcut ") && l.contains("Name=\"Ferrum\"")).unwrap_or_else(|| panic!("the Ferrum shortcut in {comp}"));
        assert!(!ide.contains("Arguments"), "{ide}");
    }
    // the desktop pair stays under DESKTOPSHORTCUT (off by default)
    let feature = &wxs[wxs.find("<Feature Id=\"DesktopIcon\"").unwrap()..];
    let feature = &feature[..feature.find("</Feature>").unwrap()];
    assert!(feature.contains("DESKTOPSHORTCUT = 0") && feature.contains("FerrumAgentDesktopShortcut"), "{feature}");
    // an upgrade keeps the choice (the level condition does not fire again), as for Collaboration
    assert!(feature.contains("Condition=\"DESKTOPSHORTCUT = 0 AND NOT Installed AND NOT WIX_UPGRADE_DETECTED\""), "{feature}");
}

fn wxs_text() -> String {
    std::fs::read_to_string(repo().join("packaging/windows/ferrum.wxs")).unwrap()
}

/// The `<Feature Id="id" ...>...</Feature>` element of the .wxs.
fn wxs_feature<'a>(wxs: &'a str, id: &str) -> &'a str {
    let start = wxs.find(&format!("<Feature Id=\"{id}\"")).unwrap_or_else(|| panic!("no feature {id}"));
    let end = wxs[start..].find("</Feature>").expect("closed") + start;
    &wxs[start..end]
}

/// Every `Id="..."` of a `<Component ` in `text`.
fn component_ids(text: &str) -> Vec<String> {
    text.split("<Component Id=\"").skip(1).map(|r| r[..r.find('"').unwrap()].to_string()).collect()
}

/// The marker files the MSI installs are named by `Feature::id`, because the first start reads
/// `<install dir>/features/<id>` (`features::first_run_defaults`): one `Name=` too many or too few,
/// or a different spelling, and a feature silently comes up off.
#[test]
fn the_msi_installs_a_marker_for_each_feature_id_and_installed() {
    let wxs = wxs_text();
    xml_well_formed(&wxs).unwrap_or_else(|e| panic!("ferrum.wxs is not well-formed XML: {e}"));
    let mut names: Vec<String> = wxs
        .lines()
        .filter(|l| l.contains("Source=\"packaging\\windows\\feature-marker.txt\""))
        .map(|l| {
            let at = l.find(" Name=\"").unwrap_or_else(|| panic!("a marker without a Name: {l}")) + 7;
            l[at..at + l[at..].find('"').unwrap()].to_string()
        })
        .collect();
    names.sort();
    let mut want: Vec<String> = ferrum::features::Feature::ALL.iter().map(|f| f.id().to_string()).collect();
    want.push("installed".into());
    want.sort();
    assert_eq!(names, want, "the markers of the .wxs against Feature::ALL's ids");
    assert!(repo().join("packaging/windows/feature-marker.txt").metadata().unwrap().len() == 0, "the marker file is empty");
    // every marker file is a File of its own component whose KeyPath is a registry value (per-user rule)
    for n in &names {
        let line = wxs.lines().find(|l| l.contains(&format!("Name=\"{n}\"")) && l.contains("feature-marker.txt")).unwrap();
        assert!(line.contains(&format!("Id=\"marker_{n}\"")) && line.contains("KeyPath=\"no\""), "{line}");
    }
    // the markers an administrator can drop follow their property; "installed" and Collaboration's do not
    for (comp, prop) in [("FeatureAgents", "AGENTS"), ("FeatureVault", "VAULT"), ("FeatureRemote", "REMOTE"), ("FeatureLanguageServers", "LANGUAGESERVERS")] {
        let c = component(&wxs, comp);
        // WiX 4/5: Condition is an attribute of Component (a child element is a build error), and an
        // uninstall that passes the property still removes the marker
        assert!(!c.contains("<Condition"), "{comp}: no Condition child element");
        let open = &c[..c.find('>').unwrap()];
        assert!(open.contains(&format!("Condition=\"{prop} &lt;&gt; 0 OR REMOVE~=&quot;ALL&quot;\"")), "{comp}: {open}");
        assert!(c.contains("KeyPath=\"yes\""), "{comp}");
        assert!(wxs.contains(&format!("<Property Id=\"{prop}\" Value=\"1\" />")), "{prop} defaults to 1");
    }
    assert!(!wxs.contains("<Condition>") && !component(&wxs, "FeatureInstalled").contains("Condition"));
    assert!(wxs.contains("<Property Id=\"COLLABORATION\" Value=\"0\" />"));
    // the properties are documented in the header
    let header = &wxs[..wxs.find("<Wix ").unwrap()];
    for p in ["COLLABORATION=1", "AGENTS=0", "VAULT=0", "REMOTE=0", "LANGUAGESERVERS=0"] {
        assert!(header.contains(p), "{p} in the header");
    }
}

/// Every feature but Collaboration ships ON in the MSI: a marker file named by its id, behind a
/// property (its id in capitals) whose default is 1 (Terminal agents too: the default,
/// which the user may change). Read as text; nothing Windows-side is run.
#[test]
fn the_msi_ships_a_marker_for_every_feature_but_collaboration_by_default() {
    let wxs = wxs_text();
    for f in ferrum::features::Feature::ALL.iter().filter(|f| f.id() != "collaboration") {
        let id = f.id();
        assert!(wxs.lines().any(|l| l.contains("<File ") && l.contains(&format!(" Name=\"{id}\"")) && l.contains("feature-marker.txt")), "no marker file {id}");
        let prop = id.to_ascii_uppercase();
        assert!(wxs.contains(&format!("<Property Id=\"{prop}\" Value=\"1\" />")), "{prop} does not default to 1");
        let comp = component(&wxs, &format!("Feature{}{}", id[..1].to_ascii_uppercase(), &id[1..]));
        let open = &comp[..comp.find('>').unwrap()];
        assert!(open.contains(&format!("Condition=\"{prop} &lt;&gt; 0 OR REMOVE~=&quot;ALL&quot;\"")), "{open}");
        assert!(wxs_feature(&wxs, "Main").contains(&format!("Id=\"marker_{id}\"")), "{id}'s marker is in Main");
    }
    assert!(wxs[..wxs.find("<Wix ").unwrap()].contains("TERMINALAGENTS=0"), "the property is documented in the header");
}

#[test]
fn the_msi_keeps_collaboration_out_of_main_and_behind_its_property() {
    let wxs = wxs_text();
    let main = wxs_feature(&wxs, "Main");
    let collab = wxs_feature(&wxs, "Collaboration");
    assert!(!main.contains("UrlHandler") && !main.contains("marker_collaboration"), "Main holds neither");
    assert!(component_ids(collab).contains(&"UrlHandler".to_string()), "{collab}");
    assert!(collab.contains("Name=\"collaboration\"") && collab.contains("Id=\"marker_collaboration\""));
    assert!(
        collab.contains("<Level Value=\"0\" Condition=\"COLLABORATION &lt;&gt; 1 AND NOT Installed AND NOT WIX_UPGRADE_DETECTED\" />"),
        "{collab}"
    );
    // the moved component keeps its GUID (an upgrade would otherwise orphan the key)
    assert!(component(&wxs, "UrlHandler").starts_with("<Component Id=\"UrlHandler\" Guid=\"0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a06\""));
    // the four values are the ones Ferrum writes itself (url_handler.rs)
    let c = component(&wxs, "UrlHandler");
    for want in [
        "Key=\"Software\\Classes\\ferrum\" Value=\"URL:Ferrum collaboration link\"",
        "Name=\"URL Protocol\" Value=\"\"",
        "Key=\"Software\\Classes\\ferrum\\DefaultIcon\" Value=\"&quot;[INSTALLFOLDER]ferrum.exe&quot;,0\"",
        "Key=\"Software\\Classes\\ferrum\\shell\\open\\command\" Value=\"&quot;[INSTALLFOLDER]ferrum.exe&quot; --open-url &quot;%1&quot;\"",
    ] {
        assert!(c.contains(want), "{want}\n{c}");
    }
    // the feature has no UI of its own and no new feature is added to the tree
    assert!(!wxs.contains("WixUI") && wxs.contains("Id=\"ARPNOMODIFY\" Value=\"1\""));
    // an uninstall removes the key Ferrum wrote, from the component that is always installed
    let installed = component(&wxs, "FeatureInstalled");
    assert!(installed.contains("<RemoveRegistryKey Id=\"RemoveFerrumUrlKey\" Root=\"HKCU\" Key=\"Software\\Classes\\ferrum\" Action=\"removeOnUninstall\" />"), "{installed}");
    assert!(main.contains("<Component Id=\"FeatureInstalled\""));
}

#[test]
fn the_msi_ships_the_symbols_font_as_a_component_and_leaves_the_others_alone() {
    let wxs = wxs_text();
    let main = wxs_feature(&wxs, "Main");
    let font = component(&wxs, "SymbolsFont");
    assert!(main.contains("<Component Id=\"SymbolsFont\""));
    assert!(
        font.contains("Source=\"$(var.BinDir)\\components\\symbols-font\\SymbolsNerdFontMono-Regular.ttf\""),
        "the path the app reads: components/<id>/<file>\n{font}"
    );
    assert!(wxs.contains("<Directory Id=\"ComponentsDir\" Name=\"components\">") && wxs.contains("<Directory Id=\"SymbolsFontDir\" Name=\"symbols-font\" />"));
    assert!(font.contains("KeyPath=\"yes\"") && font.contains("Directory=\"SymbolsFontDir\""));
    assert!(font.contains("RemoveFolder Id=\"RemoveSymbolsFontDir\"") && font.contains("RemoveFolder Id=\"RemoveComponentsDir\""));
    // FerrumExe: same GUID, the five licence files still there, and the font file is not in it
    let exe = component(&wxs, "FerrumExe");
    assert!(exe.starts_with("<Component Id=\"FerrumExe\" Guid=\"0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a01\""));
    assert_eq!(exe.matches("Source=\"$(var.BinDir)\\SymbolsNerdFont-").count(), 5, "{exe}");
    assert!(!exe.contains(".ttf"));
    // every component GUID is unique
    let mut guids: Vec<&str> = wxs.split("Guid=\"").skip(1).map(|r| &r[..36]).collect();
    let n = guids.len();
    guids.sort();
    guids.dedup();
    assert_eq!(guids.len(), n, "component GUIDs are unique");
}

/// The portable zip (`build-windows.ps1 -Package`): the marker names are read from
/// `Feature::id` in features.rs by the script, never listed in it, so they cannot drift from
/// `Feature::ALL`. The script's extraction is run here the way PowerShell runs it: the body of
/// `pub fn id(self)` up to the first line that is a lone four-space `}`, then every `=> "<id>"`.
#[test]
fn the_portable_zip_takes_its_markers_from_the_feature_ids() {
    let ps = std::fs::read_to_string(repo().join("build-windows.ps1")).unwrap();
    let src = std::fs::read_to_string(repo().join("crates/ferrum/src/features.rs")).unwrap();
    // the anchors the script uses are the ones this test runs
    assert!(ps.contains("pub fn id\\(self\\)[^{]*\\{(.*?)\\r?\\n    \\}"), "the script's pattern for Feature::id changed: update this test");
    assert!(ps.contains("crates\\ferrum\\src\\features.rs") && ps.contains("'=>\\s*\"([A-Za-z0-9-]+)\"'"));
    let at = src.find("pub fn id(self)").expect("Feature::id");
    let body_start = at + src[at..].find('{').unwrap() + 1;
    let body_end = body_start + src[body_start..].find("\n    }").expect("end of Feature::id");
    let body = &src[body_start..body_end];
    let mut ids: Vec<String> = Vec::new();
    for part in body.split("=>").skip(1) {
        let q = part.trim_start();
        assert!(q.starts_with('"'), "an arm of Feature::id that is not a string: {q:.40}");
        ids.push(q[1..1 + q[1..].find('"').unwrap()].to_string());
    }
    assert_eq!(body.matches("Feature::").count(), ids.len(), "every arm of Feature::id has a string id");
    let want: Vec<String> = ferrum::features::Feature::ALL.iter().map(|f| f.id().to_string()).collect();
    assert_eq!(ids, want, "the ids the script reads against Feature::ALL");
    // no id is written into the script (Collaboration is named: it is the one left out)
    for id in want.iter().filter(|i| *i != "collaboration") {
        for q in ['"', '\''] {
            assert!(!ps.contains(&format!("{q}{id}{q}")), "build-windows.ps1 hard-codes the feature id {id}: read it from features.rs");
        }
    }
    assert!(ps.contains("-cne \"collaboration\"") && ps.contains("@(\"installed\") + $featureIds"));
    // the zip's layout: markers, the font component with its licences beside it, no licences at the root
    assert!(ps.contains("Join-Path $stage \"features\"") && ps.contains("Join-Path $stage \"components\\symbols-font\""));
    assert!(ps.contains("Copy-Item (Join-Path $bin \"SymbolsNerdFont-*.txt\") $zipFont"));
    assert!(!ps.contains("SymbolsNerdFont-*.txt\") $stage"), "the zip's root must not hold the font's licences");
    // the zip is written with forward-slash entry names, not by Compress-Archive (backslashes on 5.1)
    assert!(ps.contains("[System.IO.Compression.ZipFile]::Open(") && ps.contains("CreateEntryFromFile") && ps.contains(".Replace('\\', '/')"));
    assert!(!ps.contains("Compress-Archive -"), "Compress-Archive writes backslash entry names on Windows PowerShell 5.1");
    assert!(ps.contains("-Encoding UTF8 -LiteralPath (Join-Path $PSScriptRoot \"crates\\ferrum\\src\\features.rs\")"));
    assert!(ps.contains("features/collaboration") && ps.contains("scripts/check-licenses.sh --components dist/components"));
}

/// The grammar DLLs (`build-windows.ps1 -Package`): built here with a static CRT, scoped to these four
/// builds; the Linux script runs with `--no-grammars --no-zip`; no id may be in the manifest twice; the
/// imports are checked; a DLL is signed before it is hashed; the zip is written with forward slashes.
#[test]
fn the_windows_script_builds_the_grammar_dlls_the_safe_way() {
    // a Windows checkout may have CRLF line endings
    let ps = std::fs::read_to_string(repo().join("build-windows.ps1")).unwrap().replace("\r\n", "\n");
    let at = |needle: &str| ps.find(needle).unwrap_or_else(|| panic!("build-windows.ps1 lacks {needle}"));
    // the Linux script writes neither grammar lines nor a zip
    // the WSL steps go through Invoke-WslScript, a non-login `bash -c`, with the arguments as a PowerShell array;
    // release-components.sh runs in WSL for windows-x86_64 with --no-grammars --no-zip
    assert!(ps.contains("Invoke-WslScript \"scripts/release-components.sh\" @(\"--out\", \"dist/components\", \"--target\", \"windows-x86_64\", \"--no-grammars\", \"--no-zip\")"));
    // +crt-static only around the four grammar builds, restored in finally, with their own target dir
    assert_eq!(ps.matches("$env:RUSTFLAGS = \"").count(), 1, "RUSTFLAGS is set once");
    let set = at("$env:RUSTFLAGS = \"-C target-feature=+crt-static\"");
    let build = at("cargo build --release --locked -p ferrum-grammar-pack --no-default-features --features $g --target-dir $grammarTarget");
    let restore = at("$env:RUSTFLAGS = $savedRustflags");
    assert!(at("$savedRustflags = $env:RUSTFLAGS") < at("try {\n        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue\n        $env:RUSTFLAGS"));
    assert!(set < build && build < restore && at("} finally {\n        if ($null -eq $savedRustflags)") < restore);
    assert!(ps.contains("target\\grammars") && ps.contains("$LASTEXITCODE -ne 0) { throw \"cargo build of the grammar DLL"));
    // everything before the cargo build of ferrum
    let ferrum_build = at("cargo build --release -p ferrum --no-default-features");
    for later in ["Get-DllImports $dll", "Get-FileHash -Algorithm SHA256 -LiteralPath $dll", "grammars-{0}`t{1}`t{2}`t{3}`n", "ferrum-components-$Version-windows-x86_64.zip"] {
        assert!(at(later) < ferrum_build, "{later} must come before the build of ferrum");
    }
    // the import check: dumpbin or llvm-objdump (throw when neither), the forbidden names
    assert!(ps.contains("dumpbin.exe") && ps.contains("llvm-objdump.exe") && ps.contains("neither dumpbin.exe nor llvm-objdump.exe"));
    assert!(ps.contains("^(VCRUNTIME|MSVCP|MSVCR|VCOMP|CONCRT)") && ps.contains("ucrtbase.dll") && ps.contains("^api-ms-win-crt-") && ps.contains("^api-ms-win-core-"));
    assert!(ps.contains("Join-Path $env:SystemRoot \"System32\""));
    assert!(ps.contains("-cmatch '^\\s+DLL Name:\\s*(\\S+)'"), "the llvm-objdump import line is matched case-sensitively and anchored");
    assert!(ps.contains("if ($imports.Count -eq 0) { throw") && ps.contains(".Replace('\\', '/')"));
    assert!(ps.contains("Remove-Item Env:CARGO_ENCODED_RUSTFLAGS") && ps.contains("$env:CARGO_ENCODED_RUSTFLAGS = $savedEncodedRustflags"));
    assert!(ps.contains("cargo build --release --locked -p ferrum-grammar-pack"));
    // a duplicate id stops the build with the id's name
    assert!(ps.contains("throw \"components.tsv lists an id twice:"));
    // signing rule: the comment sits at the hash, and Sign-File comes first
    assert!(ps.contains("Sign-File each DLL\n        # FIRST and hash it AFTER"));
    assert!(at("Sign-File $dll") < at("Get-FileHash -Algorithm SHA256 -LiteralPath $dll"));
    // the offline zip: written by the shared function (forward slashes), with the font's five licences
    assert!(ps.contains("function Write-ZipFromDirectory") && ps.contains("Write-ZipFromDirectory $zipStage $compZip") && ps.contains("Write-ZipFromDirectory $stage $zip"));
    assert_eq!(ps.matches("[System.IO.Compression.ZipFile]::Open(").count(), 1, "one zip-writing path");
    assert!(ps.contains("SymbolsNerdFont-*.txt\") -Filter") || ps.contains("-Filter \"SymbolsNerdFont-*.txt\""));
    assert!(!ps.contains("Compress-Archive -"));
    // the licence check runs after the grammar lines exist
    assert!(at("scripts/check-licenses.sh --components dist/components") > at("Write-ZipFromDirectory $zipStage $compZip"));
}

/// The MSI's `SyntaxHighlighting` feature: four child features, one component and one DLL each,
/// under `components\grammars-<group>\`, all Level 1, with new stable GUIDs; the components that existed keep
/// theirs; WiX v4/v5 syntax only (a `Condition` is an attribute, never a child element).
#[test]
fn the_msi_has_the_syntax_highlighting_feature_with_four_child_features() {
    let wxs = wxs_text();
    xml_well_formed(&wxs).unwrap_or_else(|e| panic!("ferrum.wxs is not well-formed XML: {e}"));
    let parent_at = wxs.find("<Feature Id=\"SyntaxHighlighting\" Title=\"Syntax highlighting\" Level=\"1\">").expect("the SyntaxHighlighting feature, Level 1");
    let parent = &wxs[parent_at..];
    // the parent ends at the </Feature> that follows the last child feature
    let parent = &parent[..parent.find("<!-- Collaboration").expect("Collaboration follows")];
    assert_eq!(parent.matches("<Feature Id=").count(), 5, "the parent and four children");
    let groups = [("Web", "web", "0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a0e"), ("Systems", "systems", "0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a0f"), ("Scripting", "scripting", "0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a10"), ("Data", "data", "0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7a11")];
    for (cap, g, guid) in groups {
        let start = parent.find(&format!("<Feature Id=\"Grammars{cap}\"")).unwrap_or_else(|| panic!("no feature Grammars{cap}"));
        let feat = &parent[start..];
        let feat = &feat[..feat.find("</Feature>").expect("closed")];
        assert!(feat.lines().next().unwrap().contains("Level=\"1\""), "Grammars{cap} is Level 1: {feat}");
        let c = component(&wxs, &format!("Grammars{cap}C"));
        assert!(c.contains(&format!("Guid=\"{guid}\"")) && c.contains(&format!("Directory=\"Grammars{cap}Dir\"")), "{c}");
        assert!(
            c.contains(&format!("Source=\"$(var.BinDir)\\components\\grammars-{g}\\ferrum-grammars-{g}-$(var.Version)-windows-x86_64.dll\"")),
            "the file the app reads, components/grammars-{g}/ferrum-grammars-{g}-<version>-windows-x86_64.dll\n{c}"
        );
        // per-user rule: the key path is an HKCU registry value, never a file; the folders go on uninstall
        assert!(c.contains("Root=\"HKCU\"") && c.contains("KeyPath=\"yes\"") && c.contains(&format!("<RemoveFolder Id=\"RemoveGrammars{cap}Dir\"")), "{c}");
        assert!(c.contains(&format!("<RemoveFolder Id=\"RemoveComponentsDir{cap}\" Directory=\"ComponentsDir\"")), "{c}");
        assert!(feat.contains(&format!("<Component Id=\"Grammars{cap}C\"")), "the component sits in its own feature");
        assert!(wxs.contains(&format!("<Directory Id=\"Grammars{cap}Dir\" Name=\"grammars-{g}\" />")));
    }
    // the notices of the grammar libraries: a component of the parent feature, outside the children
    assert!(parent.contains("<Component Id=\"GrammarNotices\"") && component(&wxs, "GrammarNotices").contains("ferrum-grammars-NOTICES.txt"));
    // the third-party notices and the LICENSE (when the build passes it) are a new component of Main
    let notices = component(&wxs, "ThirdPartyNotices");
    assert!(wxs_feature(&wxs, "Main").contains("<Component Id=\"ThirdPartyNotices\""));
    assert!(notices.contains("THIRD-PARTY-NOTICES.txt") && notices.contains("<?ifdef LicenseFile?>") && notices.contains("$(var.LicenseFile)") && notices.contains("KeyPath=\"yes\""));
    // WiX v4/v5: no <Condition> element anywhere, Condition only as an attribute
    assert!(!wxs.contains("<Condition"), "WiX v4/v5: Condition is an attribute of Component, never a child element");
    // GUIDs: unique; every one that existed before this task is still on its component
    let mut guids: Vec<&str> = wxs.split("Guid=\"").skip(1).map(|r| &r[..36]).collect();
    let n = guids.len();
    guids.sort();
    guids.dedup();
    assert_eq!(guids.len(), n, "component GUIDs are unique");
    for (id, guid) in [
        ("FerrumExe", "a01"), ("StartMenu", "a02"), ("DesktopShortcutC", "a05"), ("UserPath", "a03"), ("ContextMenuReg", "a04"), ("UrlHandler", "a06"),
        ("FeatureInstalled", "a07"), ("FeatureAgents", "a08"), ("FeatureCollaboration", "a09"), ("FeatureVault", "a0a"), ("FeatureRemote", "a0b"),
        ("FeatureLanguageServers", "a0c"), ("SymbolsFont", "a0d"),
    ] {
        assert!(component(&wxs, id).contains(&format!("Guid=\"0f6d7f41-58a2-4b6e-9b0a-6c2f3c1e7{guid}\"")), "the GUID of {id} changed");
    }
    // the existing components got no new file: FerrumExe keeps its eight files
    assert_eq!(component(&wxs, "FerrumExe").matches("<File ").count(), 8);
    assert!(component_ids(&wxs).contains(&"SymbolsFont".to_string()));
    // the header says the app does not read the DLLs while the exe has the grammars inside
    assert!(wxs.contains("$GrammarsAsComponents") && wxs.contains("the app never"));
}

/// The Windows package: the switch near the top decides whether the exe has the
/// grammars inside (today) or loads them; either way the DLLs are built, hashed and staged; a release needs a
/// LICENSE file; the notices are staged and checked.
#[test]
fn the_windows_script_has_the_grammar_switch_the_licence_gate_and_stages_the_layout() {
    let ps = std::fs::read_to_string(repo().join("build-windows.ps1")).unwrap().replace("\r\n", "\n");
    let at = |needle: &str| ps.find(needle).unwrap_or_else(|| panic!("build-windows.ps1 lacks {needle}"));
    // the switch: one variable near the top, off, with its comment and its condition
    // exactly one switch line, either value (flipping it must not break this test)
    assert_eq!(ps.matches("\n$GrammarsAsComponents = ").count(), 1, "exactly one switch line");
    assert!(ps.contains("\n$GrammarsAsComponents = $false\n") || ps.contains("\n$GrammarsAsComponents = $true\n"));
    assert!(at("\n$GrammarsAsComponents = ") < at("function Step"), "the switch sits at the top of the script");
    assert!(ps.contains("THE SWITCH") && ps.contains("packaging\\guides\\WINDOWS.md") && ps.contains("packaging\\guides\\INSTALL.md") && ps.contains("has never run on a real Windows machine"));
    assert!(ps.contains("$ferrumFeatures = if ($GrammarsAsComponents) { \"gpu\" } else { \"gpu,bundled-grammars\" }"));
    assert!(ps.contains("cargo build --release -p ferrum --no-default-features --features $ferrumFeatures"));
    // the DLLs are still built, hashed into the manifest and in the components zip, whatever the switch says
    assert!(at("cargo build --release --locked -p ferrum-grammar-pack") < at("cargo build --release -p ferrum --no-default-features"));
    // the LICENSE gate: before anything is built, with the message and the explicit escape
    assert!(ps.contains("[switch]$AllowNoLicense"));
    assert!(ps.contains("Add the project's LICENSE file before packaging a release."));
    // a package made without the LICENSE is named so
    assert!(ps.contains("$nameSuffix = if (Test-Path -LiteralPath $licenseFile) { \"\" } else { \"-nolicense\" }"));
    for f in ["x64$nameSuffix.zip", "x64$nameSuffix.msi"] {
        assert!(ps.contains(f), "{f}");
    }
    assert!(at("Add the project's LICENSE file before packaging a release.") < at("building the components and their manifest in WSL"));
    assert!(ps.contains("-AllowNoLicense: the repository has no LICENSE file") && ps.contains("LOCAL TESTING ONLY"));
    // the notices: the grammar notice written in WSL beside the DLLs and into the zip, both checked current by the licence script
    // (an Invoke-WslScript call with an argument array)
    assert!(ps.contains("Invoke-WslScript \"scripts/third-party-notices.sh\" @(\"--grammars\", \"--out\", \"dist/components/ferrum-grammars-NOTICES.txt\")"));
    assert!(ps.contains("Copy-Item -LiteralPath $grammarNotices -Destination $zipStage"));
    assert!(ps.contains("@(\"ferrum-grammars-NOTICES.txt\")") && ps.contains("the components zip lacks"));
    // (through Invoke-WslScript with no arguments, not `wsl.exe ... bash -l`; the default check, in WSL)
    assert!(ps.contains("Invoke-WslScript \"scripts/check-licenses.sh\" @()\n"), "the default licence check (THIRD-PARTY-NOTICES.txt is current) runs in WSL");
    assert!(ps.contains("wsl.exe --cd \"$PSScriptRoot\" -e bash -c $prologue $script @scriptArgs"), "Invoke-WslScript runs the script in WSL from the checkout");
    // staged for the MSI and the zip: the four DLLs by the manifest line (size and hash proven), the notices, the LICENSE
    assert!(ps.contains("Join-Path $bin \"components\\grammars-$g\"") && ps.contains("Join-Path $stage \"components\\grammars-$g\""));
    assert!(ps.contains("ferrum.wxs installs ferrum-grammars-$g-$Version-windows-x86_64.dll but components.tsv names"));
    assert!(ps.contains("has not the SHA-256 components.tsv lists"));
    assert!(ps.contains("THIRD-PARTY-NOTICES.txt") && ps.contains("$need += @($grammarGroups | ForEach-Object { \"components/grammars-$_/$($grammarStaged[$_])\" })"));
    assert!(ps.contains("$need += @(\"THIRD-PARTY-NOTICES.txt\", \"ferrum-grammars-NOTICES.txt\", \"ferrum-language-servers-NOTICES.txt\")"));
    // the language servers: their lines are required and summed up for the comparison with the other builds; no server
    // file is in the offline zip or the portable zip; their notices are staged for the MSI and the zip
    assert!(ps.contains("components.tsv has no language server line (lsp-*)") && ps.contains("language server lines: {0} lines, SHA-256 of the lines {1}"));
    assert!(ps.contains("-and -not $_.StartsWith(\"lsp-\") } | ForEach-Object { ($_ -split \"`t\")[1].Trim() })"));
    assert!(ps.contains("the components zip holds a language server") && ps.contains("the zip holds a language server: they are downloads"));
    assert!(ps.contains("Copy-Item -LiteralPath $lspNotices -Destination $bin"));
    assert!(at("language server lines: {0} lines") < at("Step \"the offline components zip\""));
    assert!(ps.contains("-d\", \"LicenseFile=") && ps.contains("@wixArgs"));
    // the DLLs are staged after their hash was proven, and before the MSI is built
    assert!(at("has not the SHA-256 components.tsv lists") < at("wix build packaging\\windows\\ferrum.wxs"));
}

#[test]
fn the_xml_check_finds_broken_documents() {
    assert!(xml_well_formed("<a><b x=\"1>2\"/></a>").is_ok());
    assert!(xml_well_formed("<a><b></a></b>").is_err());
    assert!(xml_well_formed("<a><b>").is_err());
    assert!(xml_well_formed("<!-- <x> --><a/>").is_ok());
}

/// A file of a tar stream (`dpkg-deb --fsys-tarfile`, `tar -xO`).
fn tar_text(archive: &Path, member: &str, deb: bool) -> String {
    let o = if deb {
        let tar = Command::new("dpkg-deb").arg("--fsys-tarfile").arg(archive).output().expect("dpkg-deb");
        let dir = tempfile::tempdir().unwrap();
        let t = dir.path().join("fs.tar");
        std::fs::write(&t, tar.stdout).unwrap();
        Command::new("tar").arg("-xOf").arg(&t).arg(member).output().expect("tar")
    } else {
        Command::new("tar").arg("-xzOf").arg(archive).arg(member).output().expect("tar")
    };
    assert!(o.status.success(), "{member}: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn desktop_key<'a>(entry: &'a str, group: &str, key: &str) -> Option<&'a str> {
    let mut in_group = false;
    for l in entry.lines() {
        if l.starts_with('[') {
            in_group = l == format!("[{group}]");
        } else if in_group && let Some(v) = l.strip_prefix(&format!("{key}=")) {
            return Some(v);
        }
    }
    None
}

fn assert_entries(main: &str, agent: &str, exec: &str, what: &str) {
    assert_eq!(desktop_key(agent, "Desktop Entry", "Name"), Some("Ferrum Agent"), "{what}: {agent}");
    assert_eq!(desktop_key(agent, "Desktop Entry", "Exec"), Some(format!("{exec} --agent").as_str()), "{what}: {agent}");
    assert_eq!(desktop_key(agent, "Desktop Entry", "Icon"), Some("ferrum"), "{what}");
    assert_eq!(desktop_key(agent, "Desktop Entry", "StartupWMClass"), Some("ferrum"), "{what}: same window class as the IDE");
    assert_eq!(desktop_key(agent, "Desktop Entry", "Categories"), desktop_key(main, "Desktop Entry", "Categories"), "{what}");
    assert_eq!(desktop_key(main, "Desktop Entry", "Exec"), Some(format!("{exec} %F").as_str()), "{what}: {main}");
    assert_eq!(desktop_key(main, "Desktop Entry", "Actions"), Some("agent;"), "{what}: {main}");
    assert_eq!(desktop_key(main, "Desktop Action agent", "Name"), Some("Agent Mode"), "{what}: {main}");
    assert_eq!(desktop_key(main, "Desktop Action agent", "Exec"), Some(format!("{exec} --agent").as_str()), "{what}: {main}");
}

/// `scripts/package-linux.sh --bin <this build's ferrum>`: the .deb and the tar.gz carry
/// both desktop entries; `install.sh` into a temporary prefix writes both with `Exec`
/// rewritten to the installed binary, which runs `--agent`; the uninstallers remove them.
/// Ignored: it strips and compresses the whole binary (run it with `--ignored`).
#[test]
#[ignore]
fn package_linux_installs_the_agent_launcher() {
    if Command::new("dpkg-deb").arg("--version").output().is_err() {
        eprintln!("dpkg-deb not installed: skipped");
        return;
    }
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut cmd = Command::new("bash");
    cmd.arg(repo().join("scripts/package-linux.sh")).arg("--dev-no-components").arg("--bin").arg(env!("CARGO_BIN_EXE_ferrum")).arg("--out").arg(out_dir.path());
    let o = common::output(&mut cmd);
    assert!(o.status.success(), "{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let find = |suffix: &str| {
        std::fs::read_dir(out_dir.path()).unwrap().flatten().map(|e| e.path()).find(|p| p.to_string_lossy().ends_with(suffix)).unwrap_or_else(|| panic!("no {suffix}"))
    };
    // Deb
    let deb = find(".deb");
    let list = Command::new("dpkg-deb").arg("-c").arg(&deb).output().expect("dpkg-deb -c");
    let list = String::from_utf8_lossy(&list.stdout);
    for f in ["usr/share/applications/ferrum.desktop", "usr/share/applications/ferrum-agent.desktop"] {
        assert!(list.contains(f), "{f} missing:\n{list}");
    }
    let main = tar_text(&deb, "./usr/share/applications/ferrum.desktop", true);
    let agent = tar_text(&deb, "./usr/share/applications/ferrum-agent.desktop", true);
    assert_entries(&main, &agent, "ferrum", ".deb");
    // tar.gz
    let tgz = find(".tar.gz");
    let t = Command::new("tar").arg("tzf").arg(&tgz).output().expect("tar");
    let t = String::from_utf8_lossy(&t.stdout).into_owned();
    let top = t.lines().next().unwrap().split('/').next().unwrap().to_string();
    assert!(t.lines().any(|l| l == format!("{top}/ferrum-agent.desktop")), "{t}");
    let main = tar_text(&tgz, &format!("{top}/ferrum.desktop"), false);
    let agent = tar_text(&tgz, &format!("{top}/ferrum-agent.desktop"), false);
    assert_entries(&main, &agent, "ferrum", "tar.gz");
    // install.sh into a temporary prefix
    let root = tempfile::tempdir().unwrap();
    let st = Command::new("tar").arg("xzf").arg(&tgz).arg("-C").arg(root.path()).status().unwrap();
    assert!(st.success());
    let prefix = root.path().join("prefix");
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let install = |args: &[&str]| {
        let mut c = Command::new("sh");
        c.arg(root.path().join(&top).join("install.sh")).args(args).env("PREFIX", &prefix).env("HOME", &home);
        let o = common::output(&mut c);
        assert!(o.status.success(), "install.sh {args:?}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    };
    install(&[]);
    let apps = prefix.join("share/applications");
    let bin = prefix.join("bin/ferrum");
    let main = std::fs::read_to_string(apps.join("ferrum.desktop")).unwrap();
    let agent = std::fs::read_to_string(apps.join("ferrum-agent.desktop")).expect("ferrum-agent.desktop installed");
    assert_entries(&main, &agent, &bin.to_string_lossy(), "install.sh");
    // the installed launcher's command line runs: `<bin> --agent` with a script
    let exec = desktop_key(&agent, "Desktop Entry", "Exec").unwrap().to_string();
    let mut words = exec.split(' ');
    let (prog, arg) = (words.next().unwrap(), words.next().unwrap());
    let dump = root.path().join("st.json");
    let script = root.path().join("s.txt");
    std::fs::write(&script, format!("settle\ndump-state {}\n", dump.display())).unwrap();
    let mut c = Command::new(prog);
    c.arg("--no-render").arg("--script").arg(&script).arg(arg).env("FERRUM_CONFIG_DIR", root.path().join("cfg")).env("FERRUM_STATE_DIR", root.path().join("state")).env("HOME", &home);
    let o = common::output(&mut c);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let st: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&dump).unwrap()).unwrap();
    assert_eq!(st["mode"], "agent");
    // the standalone uninstaller removes both entries
    let un = prefix.join("share/ferrum/uninstall.sh");
    let o = common::output(Command::new("sh").arg(&un).env("HOME", &home));
    assert!(o.status.success());
    assert!(!apps.join("ferrum.desktop").exists() && !apps.join("ferrum-agent.desktop").exists(), "uninstall.sh removed both entries");
    assert!(!bin.exists());
    // and `install.sh --uninstall` too
    install(&[]);
    assert!(apps.join("ferrum-agent.desktop").exists());
    install(&["--uninstall"]);
    assert!(!apps.join("ferrum.desktop").exists() && !apps.join("ferrum-agent.desktop").exists(), "install.sh --uninstall removed both entries");
}

/// The generated notices are compared byte for byte by the licence check, so a Windows checkout must not turn
/// their line ends into CRLF (`core.autocrlf`): the attribute pins them.
#[test]
fn the_files_the_licence_check_compares_keep_lf_line_ends() {
    // A copy of the tree without its git data (an exported copy) has no attributes to ask git about:
    // the rules in `.gitattributes` are read instead.
    if !repo().join(".git").exists() {
        let attrs = std::fs::read_to_string(repo().join(".gitattributes")).expect(".gitattributes");
        let rules: Vec<Vec<&str>> = attrs.lines().map(|l| l.split_whitespace().collect()).collect();
        for pat in ["THIRD-PARTY-NOTICES.txt", "packaging/licenses/*.txt"] {
            assert!(rules.iter().any(|r| r.first() == Some(&pat) && r.contains(&"text") && r.contains(&"eol=lf")), "{pat} needs `text eol=lf` in .gitattributes: {attrs}");
        }
        return;
    }
    for f in ["THIRD-PARTY-NOTICES.txt", "packaging/licenses/SOURCES.txt", "packaging/licenses/musl-1.2.5-COPYRIGHT.txt"] {
        let o = Command::new("git").current_dir(repo()).args(["check-attr", "text", "eol", "--", f]).output().expect("git");
        let t = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(t.contains("text: set") && t.contains("eol: lf"), "{f} needs `text eol=lf` in .gitattributes: {t}");
    }
}

/// The user guides that the packages ship live in `packaging/guides`, and both package scripts copy
/// them from there (the Windows zip as `INSTALL.md` and `README-WINDOWS.md`, the Linux packages as
/// `INSTALL.md`). A guide names no file that no package ships: no link into the source tree's
/// documents and no other markdown file but the one shipped beside it.
#[test]
fn the_shipped_guides_come_from_packaging_guides_and_name_no_unshipped_file() {
    let install = std::fs::read_to_string(repo().join("packaging/guides/INSTALL.md")).expect("packaging/guides/INSTALL.md");
    let windows = std::fs::read_to_string(repo().join("packaging/guides/WINDOWS.md")).expect("packaging/guides/WINDOWS.md");
    let linux = std::fs::read_to_string(repo().join("scripts/package-linux.sh")).unwrap();
    assert!(linux.contains("\"$REPO/packaging/guides/INSTALL.md\" \"$T/INSTALL.md\""), "the tar.gz carries INSTALL.md");
    assert!(linux.contains("\"$REPO/packaging/guides/INSTALL.md\" \"$D/usr/share/doc/ferrum/INSTALL.md\""), "the .deb carries INSTALL.md");
    assert!(!linux.contains("[ -f \"$REPO/packaging/guides/INSTALL.md\" ]"), "a missing guide stops the packaging");
    assert!(linux.contains("Full instructions: INSTALL.md (shipped beside this file)."));
    let ps = std::fs::read_to_string(repo().join("build-windows.ps1")).unwrap().replace("\r\n", "\n");
    assert!(ps.contains("(Join-Path $PSScriptRoot \"packaging\\guides\\INSTALL.md\") (Join-Path $stage \"INSTALL.md\")"));
    assert!(ps.contains("(Join-Path $PSScriptRoot \"packaging\\guides\\WINDOWS.md\") (Join-Path $stage \"README-WINDOWS.md\")"));
    for (name, text) in [("INSTALL.md", &install), ("WINDOWS.md", &windows)] {
        for bad in ["docs/", "docs\\", "Summary.md", ".work/", "ROADMAP", "AGENT_MODE.md", "TERMINAL_AGENTS.md"] {
            assert!(!text.contains(bad), "{name} mentions {bad}");
        }
    }
    // the only other file a guide names is its sibling, which ships beside it
    assert!(windows.contains("`INSTALL.md`") && install.contains("`README-WINDOWS.md`"));
}
