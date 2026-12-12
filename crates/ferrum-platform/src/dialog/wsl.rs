//! The Windows file picker for Ferrum running under WSL (pure parts; spawning is in
//! `unix.rs`).
//!
//! Under WSLg there is usually no desktop portal and no zenity, so without this a WSL user
//! gets the built-in dialog. When enabled (`ferrum.dialogs.wslWindowsPicker`, default on,
//! used only when no Linux dialog program exists), the request runs Windows PowerShell
//! non-interactively — `powershell.exe -NoProfile -NonInteractive -STA -EncodedCommand
//! <fixed script>` — with `System.Windows.Forms` dialogs, and the answer is translated
//! with `wslpath -u`.
//!
//! Injection safety: the script is a constant; every value (title, start folder, file name,
//! filters) reaches it base64-encoded in environment variables (`WSLENV` forwards them),
//! and paths come back base64-encoded too (no console code page, quoting or newline
//! ambiguity). Both programs must resolve to absolute paths outside every workspace
//! folder, and `powershell.exe` must lie under `/mnt/<drive>/Windows/`.

use super::{DialogKind, DialogRequest};

/// Is this process running under WSL?
pub fn is_wsl() -> bool {
    #[cfg(target_os = "linux")]
    {
        if std::path::Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists() || std::env::var_os("WSL_DISTRO_NAME").is_some() {
            return true;
        }
        std::fs::read_to_string("/proc/sys/kernel/osrelease").is_ok_and(|s| looks_like_wsl_release(&s))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// `/proc/sys/kernel/osrelease` of a WSL kernel (`6.6.36.3-microsoft-standard-WSL2`).
pub fn looks_like_wsl_release(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    l.contains("microsoft") || l.contains("wsl")
}

/// `/mnt/<drive>/Windows/...` (case-insensitive): a program of the Windows installation.
pub fn is_windows_system_program(path: &str) -> bool {
    let l = path.to_ascii_lowercase();
    let Some(rest) = l.strip_prefix("/mnt/") else { return false };
    let mut it = rest.splitn(3, '/');
    let (Some(drive), Some(win), Some(tail)) = (it.next(), it.next(), it.next()) else { return false };
    drive.len() == 1 && drive.as_bytes()[0].is_ascii_lowercase() && win == "windows" && !tail.is_empty() && !tail.split('/').any(|c| c == "..")
}

/// Standard locations of Windows PowerShell 5.1 (tried when `powershell.exe` is not in PATH).
pub const POWERSHELL_FALLBACKS: &[&str] = &[
    "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
    "/mnt/c/WINDOWS/System32/WindowsPowerShell/v1.0/powershell.exe",
];

/// The fixed helper script (values arrive in `FERRUM_DLG_*`, base64 UTF-8).
pub const SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
function D($n) { $v = [Environment]::GetEnvironmentVariable($n); if ($v) { [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($v)) } else { '' } }
function W($s) { [Console]::Out.Write($s + [char]10) }
function P($p) { W ('PATH ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($p))) }
$kind = D 'FERRUM_DLG_KIND'
$title = D 'FERRUM_DLG_TITLE'
$dir = D 'FERRUM_DLG_DIR'
$name = D 'FERRUM_DLG_NAME'
$filter = D 'FERRUM_DLG_FILTER'
Add-Type -AssemblyName System.Windows.Forms
if ($kind -eq 'probe') { W ('PROBE ' + [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($title + '|' + $dir + '|' + $name + '|' + $filter))); exit 0 }
[System.Windows.Forms.Application]::EnableVisualStyles()
$owner = New-Object System.Windows.Forms.Form
$owner.TopMost = $true
if ($kind -eq 'folder') {
  $d = New-Object System.Windows.Forms.FolderBrowserDialog
  $d.Description = $title
  $d.ShowNewFolderButton = $true
  if ($dir) { $d.SelectedPath = $dir }
} elseif ($kind -eq 'save') {
  $d = New-Object System.Windows.Forms.SaveFileDialog
  $d.OverwritePrompt = $true
  $d.Title = $title
  $d.FileName = $name
  if ($dir) { $d.InitialDirectory = $dir }
  if ($filter) { $d.Filter = $filter }
} else {
  $d = New-Object System.Windows.Forms.OpenFileDialog
  $d.Title = $title
  $d.Multiselect = ($kind -eq 'files')
  $d.CheckFileExists = $true
  if ($dir) { $d.InitialDirectory = $dir }
  if ($filter) { $d.Filter = $filter }
}
$r = $d.ShowDialog($owner)
$owner.Dispose()
if ($r -ne [System.Windows.Forms.DialogResult]::OK) { W 'CANCEL'; exit 0 }
if ($kind -eq 'folder') { P $d.SelectedPath } elseif ($kind -eq 'files') { foreach ($f in $d.FileNames) { P $f } } else { P $d.FileName }
exit 0
"#;

/// `-EncodedCommand` argument: base64 of the UTF-16LE script.
pub fn encoded_script() -> String {
    let utf16: Vec<u8> = SCRIPT.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    super::parse::base64_encode(&utf16)
}

/// The fixed argv after the program.
pub fn argv() -> Vec<String> {
    ["-NoProfile", "-NonInteractive", "-STA", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]
        .iter()
        .map(|s| s.to_string())
        .chain(std::iter::once(encoded_script()))
        .collect()
}

pub const ENV_NAMES: &[&str] = &["FERRUM_DLG_KIND", "FERRUM_DLG_TITLE", "FERRUM_DLG_DIR", "FERRUM_DLG_NAME", "FERRUM_DLG_FILTER"];

/// `kind` tag the script understands.
pub fn kind_tag(kind: &DialogKind) -> &'static str {
    match kind {
        DialogKind::OpenFolder => "folder",
        DialogKind::OpenFile { multiple: true } => "files",
        DialogKind::OpenFile { multiple: false } => "file",
        DialogKind::SaveFile { .. } => "save",
    }
}

/// .NET `Filter` string: `Rust (*.rs)|*.rs|All files (*.*)|*.*`. Names lose `|`;
/// extensions keep only `[A-Za-z0-9_-]`.
pub fn net_filter(filters: &[(String, Vec<String>)]) -> String {
    let mut parts = Vec::new();
    for (name, exts) in filters {
        let exts: Vec<String> = exts.iter().map(|e| clean_ext(e)).filter(|e| !e.is_empty()).map(|e| format!("*.{e}")).collect();
        if exts.is_empty() {
            continue;
        }
        let name: String = name.chars().filter(|c| *c != '|' && !c.is_control()).collect();
        parts.push(format!("{name} ({})|{}", exts.join(", "), exts.join(";")));
    }
    if parts.is_empty() {
        return String::new();
    }
    parts.push("All files (*.*)|*.*".into());
    parts.join("|")
}

pub(crate) fn clean_ext(e: &str) -> String {
    e.trim_start_matches('.').chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect()
}

/// The `FERRUM_DLG_*` environment (values base64 UTF-8) for `req`; `win_dir` is the start
/// folder already translated to a Windows path.
pub fn env_for(req: &DialogRequest, win_dir: Option<&str>) -> Vec<(String, String)> {
    let b = |s: &str| super::parse::base64_encode(s.as_bytes());
    let name = match &req.kind {
        DialogKind::SaveFile { suggested_name } => suggested_name.as_str(),
        _ => "",
    };
    vec![
        ("FERRUM_DLG_KIND".into(), b(kind_tag(&req.kind))),
        ("FERRUM_DLG_TITLE".into(), b(&req.title)),
        ("FERRUM_DLG_DIR".into(), b(win_dir.unwrap_or(""))),
        ("FERRUM_DLG_NAME".into(), b(name)),
        ("FERRUM_DLG_FILTER".into(), b(&net_filter(&req.filters))),
    ]
}

/// `WSLENV` forwarding our variables (kept after the existing entries).
pub fn wslenv(existing: Option<&str>) -> String {
    let mut v: Vec<String> = existing.unwrap_or("").split(':').filter(|s| !s.is_empty()).map(str::to_string).collect();
    for n in ENV_NAMES {
        if !v.iter().any(|e| e.split('/').next() == Some(n)) {
            v.push(n.to_string());
        }
    }
    v.join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_programs_only_from_the_windows_folder() {
        assert!(is_windows_system_program("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe"));
        assert!(is_windows_system_program("/mnt/d/WINDOWS/System32/WindowsPowerShell/v1.0/powershell.exe"));
        for bad in ["/home/me/proj/powershell.exe", "/mnt/c/Users/me/powershell.exe", "/mnt/c/Windows", "/mnt/c/Windows/../Users/x.exe", "/mnt/cc/Windows/x.exe", "powershell.exe", "/mnt/c/WindowsApps/x.exe"] {
            assert!(!is_windows_system_program(bad), "{bad}");
        }
    }

    #[test]
    fn values_never_reach_the_script_text() {
        let req = DialogRequest {
            kind: DialogKind::SaveFile { suggested_name: "a'; Remove-Item C:\\ -Recurse; '.txt".into() },
            title: "Save As $(calc)".into(),
            filters: vec![("Rust | evil".into(), vec!["rs".into(), "../x".into(), "".into()])],
            ..Default::default()
        };
        let env = env_for(&req, Some("C:\\Users\\me"));
        for (_, v) in &env {
            assert!(v.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c)), "{v}");
        }
        let argv = argv();
        assert!(argv.iter().all(|a| a.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/=-".contains(&c))));
        let f = net_filter(&req.filters);
        assert_eq!(f, "Rust  evil (*.rs, *.x)|*.rs;*.x|All files (*.*)|*.*");
        assert_eq!(net_filter(&[]), "");
        // The script itself has no double-quoted (interpolating) strings.
        assert!(!SCRIPT.contains('"'));
    }

    #[test]
    fn wslenv_appends() {
        assert_eq!(wslenv(None), ENV_NAMES.join(":"));
        assert_eq!(wslenv(Some("FOO/u:FERRUM_DLG_KIND")), format!("FOO/u:FERRUM_DLG_KIND:{}", ENV_NAMES[1..].join(":")));
    }

    #[test]
    fn wsl_release_detection() {
        assert!(looks_like_wsl_release("6.18.33.2-microsoft-standard-WSL2\n"));
        assert!(!looks_like_wsl_release("6.8.0-45-generic\n"));
    }
}
