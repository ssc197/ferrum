//! Windows (MSVC) only: embed `windows/ferrum.exe.manifest` (per-monitor-v2 DPI awareness,
//! long paths, UTF-8 code page, asInvoker) and, when `rc.exe` is available, the icon
//! resource.
//!
//! Every target: `server_embed.rs` for `host::bundle`. With the `embed-server` feature the
//! static Linux `ferrum-server` is embedded (`include_bytes!`) so the Windows build can
//! install it into WSL distributions. The binary comes from `FERRUM_EMBED_SERVER` (a path),
//! else the reproducible musl build of `scripts/build-server.sh`
//! (`<workspace>/target/x86_64-unknown-linux-musl/release-server/ferrum-server`); a missing
//! binary with the feature on is a build error saying how to make one. Without the feature
//! nothing is embedded and the app uses `FERRUM_SERVER_BIN` or a `ferrum-server` next to
//! the executable at run time.

// The line rules of the component list: the very file `ferrum-components` parses with.
#[path = "../ferrum-components/src/rules.rs"]
#[allow(dead_code)]
mod rules;

fn main() {
    embed_server();
    embed_manifest();
    println!("cargo:rerun-if-changed=windows/ferrum.exe.manifest");
    println!("cargo:rerun-if-changed=windows/ferrum.rc");
    println!("cargo:rerun-if-changed=windows/ferrum.ico");
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os != "windows" {
        return;
    }
    if env != "msvc" {
        println!("cargo:warning=ferrum: manifest/icon embedding is only wired for the MSVC toolchain");
        return;
    }
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join("windows");
    let manifest = dir.join("ferrum.exe.manifest");
    println!("cargo:rustc-link-arg-bin=ferrum=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bin=ferrum=/MANIFESTINPUT:{}", manifest.display());
    // The icon needs the resource compiler (Windows SDK). Optional: skipped when absent.
    let template = dir.join("ferrum.rc");
    let ico = dir.join("ferrum.ico");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let out = out_dir.join("ferrum.res");
    if !template.exists() || !ico.exists() {
        return;
    }
    // Fill the template (icon path, version from Cargo.toml) into OUT_DIR.
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let num = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0).to_string();
    let rc_text = std::fs::read_to_string(&template)
        .unwrap_or_default()
        .replace("@ICON@", &ico.to_string_lossy().replace('\\', "/"))
        .replace("@VERSION@", &version)
        .replace("@MAJOR@", &num("CARGO_PKG_VERSION_MAJOR"))
        .replace("@MINOR@", &num("CARGO_PKG_VERSION_MINOR"))
        .replace("@PATCH@", &num("CARGO_PKG_VERSION_PATCH"));
    let rc = out_dir.join("ferrum_generated.rc");
    if std::fs::write(&rc, rc_text).is_err() {
        return;
    }
    let Some(tool) = std::env::var("FERRUM_RC").ok().map(std::path::PathBuf::from).or_else(find_rc) else {
        // Cross-checking from another host: no resource compiler, and no binary is linked anyway.
        if cfg!(windows) {
            println!("cargo:warning=ferrum: rc.exe (Windows SDK) not found; building without the icon (set FERRUM_RC)");
        }
        return;
    };
    // winver.h comes from the SDK that rc.exe belongs to (the INCLUDE variable of an MSVC shell also works).
    let mut cmd = std::process::Command::new(&tool);
    cmd.arg("/nologo");
    for d in sdk_include(&tool).unwrap_or_default() {
        cmd.arg("/I").arg(d);
    }
    match cmd.arg("/fo").arg(&out).arg(&rc).current_dir(&dir).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bin=ferrum={}", out.display()),
        _ => println!("cargo:warning=ferrum: `{}` failed; building without the icon and version info", tool.display()),
    }
}

/// The `um` and `shared` include directories of the Windows SDK that `rc.exe` belongs to
/// (`<kit>/bin/<ver>/x64/rc.exe` -> `<kit>/Include/<ver>/...`), for `winver.h`.
fn sdk_include(rc: &std::path::Path) -> Option<Vec<std::path::PathBuf>> {
    let ver_dir = rc.parent()?.parent()?;
    let kit = ver_dir.parent()?.parent()?;
    let inc = kit.join("Include").join(ver_dir.file_name()?);
    Some(["um", "shared"].iter().map(|d| inc.join(d)).filter(|d| d.is_dir()).collect())
}

fn embed_server() {
    use std::path::PathBuf;
    println!("cargo:rerun-if-env-changed=FERRUM_EMBED_SERVER");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("server_embed.rs");
    let code = if std::env::var_os("CARGO_FEATURE_EMBED_SERVER").is_some() {
        let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
        let default = manifest.join("../../target/x86_64-unknown-linux-musl/release-server/ferrum-server");
        let src = std::env::var_os("FERRUM_EMBED_SERVER").map(PathBuf::from).unwrap_or(default);
        let src = match std::fs::canonicalize(&src) {
            Ok(p) => p,
            Err(e) => panic!(
                "feature `embed-server`: no server binary at {} ({e}). Build it in WSL with scripts/build-server.sh and set FERRUM_EMBED_SERVER to its path.",
                src.display()
            ),
        };
        let head = std::fs::read(&src).ok().and_then(|b| b.get(..4).map(<[u8]>::to_vec));
        if head.as_deref() != Some(b"\x7fELF".as_slice()) {
            panic!("feature `embed-server`: {} is not a Linux (ELF) binary", src.display());
        }
        println!("cargo:rerun-if-changed={}", src.display());
        let lit = format!("{:?}", src.to_string_lossy());
        format!("/// The Linux server (embedded at build time).\npub static EMBEDDED_SERVER: Option<&[u8]> = Some(include_bytes!({lit}));\n")
    } else {
        "/// No embedded server in this build.\npub static EMBEDDED_SERVER: Option<&[u8]> = None;\n".to_string()
    };
    if std::fs::read_to_string(&dest).ok().as_deref() != Some(code.as_str()) {
        std::fs::write(&dest, code).expect("write server_embed.rs");
    }
}

/// The component ids with a fixed name: the ids a manifest line may carry besides a language
/// server's (`lsp-<server>-<platform>`, which `rules::check_line` itself knows). The unit test
/// `build_ids_match_the_crate` compares this list with `ferrum_components::manifest::IDS`.
const BUILD_IDS: [&str; 7] =
    ["server-x86_64", "server-aarch64", "symbols-font", "grammars-web", "grammars-systems", "grammars-scripting", "grammars-data"];

/// `components_manifest.rs`: the component list built into the executable. It decides what Ferrum
/// will ever run or load after a download, so a list that would not parse at run time is a build
/// error here (a release binary without a usable list has no font, no grammars and no server
/// download). `FERRUM_COMPONENTS_MANIFEST` names the TSV file; without it the list is empty.
fn embed_manifest() {
    use std::path::PathBuf;
    println!("cargo:rerun-if-env-changed=FERRUM_COMPONENTS_MANIFEST");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("components_manifest.rs");
    let tsv = match std::env::var_os("FERRUM_COMPONENTS_MANIFEST").filter(|v| !v.is_empty()) {
        Some(p) => {
            // An `include_str!` of a relative path would resolve against OUT_DIR.
            let path = match std::fs::canonicalize(&p) {
                Ok(c) => c,
                Err(e) => panic!("FERRUM_COMPONENTS_MANIFEST: no manifest at {} ({e})", PathBuf::from(&p).display()),
            };
            println!("cargo:rerun-if-changed={}", path.display());
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("FERRUM_COMPONENTS_MANIFEST: cannot read {}: {e}", path.display()));
            check_manifest(&text);
            format!("pub static MANIFEST_TSV: &str = include_str!({:?});\n", path.to_string_lossy())
        }
        None => "pub static MANIFEST_TSV: &str = \"\";\n".to_string(),
    };
    let ids = BUILD_IDS.iter().map(|i| format!("{i:?}")).collect::<Vec<_>>().join(", ");
    let code = format!("/// The component list built into this executable (a TSV; empty in a development build).\n{tsv}/// The ids `build.rs` checked the list against.\npub static BUILD_IDS: &[&str] = &[{ids}];\n");
    if std::fs::read_to_string(&dest).ok().as_deref() != Some(code.as_str()) {
        std::fs::write(&dest, code).expect("write components_manifest.rs");
    }
}

/// Every line must pass `ferrum_components::rules::check_line` (this very file, included above):
/// 4 tab fields, an id of `BUILD_IDS` or a language server's, a plain file name, a canonical size, 64 hex digits. The
/// run-time parser (`manifest::parse_tsv`) applies the same function, and also refuses a
/// duplicate id, which is checked here too.
fn check_manifest(text: &str) {
    let mut seen: Vec<&str> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let n = i + 1;
        let f = rules::check_line(line, &BUILD_IDS).unwrap_or_else(|e| panic!("FERRUM_COMPONENTS_MANIFEST line {n}: {e}: {line:?}"));
        if seen.contains(&f.id) {
            panic!("FERRUM_COMPONENTS_MANIFEST line {n}: id {:?} appears twice: {line:?}", f.id);
        }
        seen.push(f.id);
    }
}

/// The newest x64 `rc.exe` of an installed Windows 10/11 SDK (host must be Windows).
fn find_rc() -> Option<std::path::PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let pf86 = std::env::var_os("ProgramFiles(x86)")?;
    let bin = std::path::PathBuf::from(pf86).join("Windows Kits").join("10").join("bin");
    let mut vers: Vec<std::path::PathBuf> =
        std::fs::read_dir(&bin).ok()?.flatten().map(|e| e.path().join("x64").join("rc.exe")).filter(|p| p.is_file()).collect();
    vers.sort();
    vers.pop()
}
