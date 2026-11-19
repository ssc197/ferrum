//! Windows (MSVC) only: embed `windows/ferrum.exe.manifest` (per-monitor-v2 DPI awareness,
//! long paths, UTF-8 code page, asInvoker) and, when `rc.exe` is available, the icon
//! resource. Every other target: nothing.

fn main() {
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
    let rc = dir.join("ferrum.rc");
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("ferrum.res");
    if !rc.exists() || !dir.join("ferrum.ico").exists() {
        return;
    }
    let Some(tool) = std::env::var("FERRUM_RC").ok().map(std::path::PathBuf::from).or_else(find_rc) else {
        // Cross-checking from another host: no resource compiler, and no binary is linked anyway.
        if cfg!(windows) {
            println!("cargo:warning=ferrum: rc.exe (Windows SDK) not found; building without the icon (set FERRUM_RC)");
        }
        return;
    };
    match std::process::Command::new(&tool).arg("/nologo").arg("/fo").arg(&out).arg(&rc).current_dir(&dir).status() {
        Ok(s) if s.success() => println!("cargo:rustc-link-arg-bin=ferrum={}", out.display()),
        _ => println!("cargo:warning=ferrum: `{}` failed; building without the icon", tool.display()),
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
