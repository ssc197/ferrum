//! The per-user `ferrum://` URL handler: Ferrum registers it when Collaboration is turned on and removes it when it is turned off, so
//! that invitation links are clickable although a default install registers nothing.
//!
//! All the logic (what is written, when it is written, what may be removed) is here, on every
//! platform, against the [`Registry`] trait. Only [`WindowsRegistry`] touches the real registry, and
//! it exists only on Windows. In scripted test mode the registry is always a [`FakeRegistry`]: no test
//! and nothing run on another platform ever writes a real key.
//!
//! The Windows implementation writes under `HKEY_CURRENT_USER\Software\Classes\ferrum` only (the
//! per-user classes root: never the machine-wide hive, never needs elevation) and the four values the
//! installer's `UrlHandler` component writes (`packaging/windows/ferrum.wxs`).
//!
//! The registry call can be slow or blocked: [`sync`] runs it on a short-lived thread of its own and
//! never on the UI thread. It sends nothing and wakes nothing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The key, below `HKEY_CURRENT_USER`.
pub const KEY: &str = r"Software\Classes\ferrum";
/// The default value of the key.
pub const KEY_TEXT: &str = "URL:Ferrum collaboration link";

/// Where the handler lives. `command` is the stored `shell\open\command`, `None` when the key (or the
/// value) does not exist.
pub trait Registry: Send + Sync {
    fn command(&self) -> std::io::Result<Option<String>>;
    /// Write the four values for `exe`.
    fn register(&self, exe: &Path) -> std::io::Result<()>;
    /// Delete the key and its subkeys (missing is not an error).
    fn unregister(&self) -> std::io::Result<()>;
    /// What a recording registry was asked to do (`None` for a real one): the state dump shows it.
    fn recorded(&self) -> Option<Vec<String>> {
        None
    }
}

/// The command this build would write for `exe`: `"<exe>" --open-url "%1"`.
///
/// The link is the last argument, right after `--open-url`, in quotes. That is how the argument parser
/// reads it (`collab::url::split_url_arg`): exactly one `--open-url`, the link last. Anything that
/// breaks out of the quotes adds arguments, and then Ferrum ignores the whole command line. A path
/// with a double quote (not possible on Windows) is refused.
pub fn command_line(exe: &Path) -> std::io::Result<String> {
    let exe = exe.to_string_lossy();
    if exe.contains('"') || exe.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "the program path cannot be written into a command line"));
    }
    Ok(format!("\"{exe}\" --open-url \"%1\""))
}

/// `"<exe>",0`: the icon value.
pub fn icon_value(exe: &Path) -> String {
    format!("\"{}\",0", exe.to_string_lossy())
}

/// The same command? (Windows paths ignore case; a stored command that differs only by case names the
/// same program.)
fn same_command(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Bring the registry to what `on` says for `exe`. On: write the four values unless the stored
/// command is already the one this build would write. Off: delete the key only when the stored command
/// is the one this build would write (a key written by another installation, or by something else, is
/// not ours to remove). Returns whether it wrote or deleted.
pub fn apply(reg: &dyn Registry, on: bool, exe: &Path) -> std::io::Result<bool> {
    let want = command_line(exe)?;
    let stored = reg.command()?;
    let ours = stored.as_deref().is_some_and(|s| same_command(s, &want));
    if on {
        if ours {
            return Ok(false);
        }
        reg.register(exe)?;
        Ok(true)
    } else if ours {
        reg.unregister()?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Calls of [`sync`] run one at a time, and each applies the LATEST wanted state, so that a quick off
/// then on (or the start-up call followed by an edit) cannot finish in the wrong order and leave the
/// key opposite to the setting.
static GATE: Mutex<()> = Mutex::new(());
/// 0: nothing asked, 1: on, 2: off.
static WANTED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// [`apply`] on a short-lived thread (`ferrum-url-handler`): the registry can be slow or blocked and
/// the UI thread never waits for it. An error is logged at warn. Nothing is sent and nothing woken.
pub fn sync(reg: Arc<dyn Registry>, on: bool, exe: PathBuf) {
    use std::sync::atomic::Ordering;
    WANTED.store(if on { 1 } else { 2 }, Ordering::SeqCst);
    let spawned = std::thread::Builder::new().name("ferrum-url-handler".into()).spawn(move || {
        let _one_at_a_time = GATE.lock().unwrap_or_else(|e| e.into_inner());
        let on = WANTED.load(Ordering::SeqCst) != 2;
        match apply(&*reg, on, &exe) {
            Ok(wrote) => log::info!("url handler: {} ({})", if on { "registered" } else { "removed" }, if wrote { "changed" } else { "nothing to do" }),
            Err(e) => log::warn!("url handler: the registry could not be {}: {e}", if on { "written" } else { "cleaned" }),
        }
    });
    if let Err(e) = spawned {
        log::warn!("url handler: no thread: {e}");
    }
}

/// The registry of this process: a recording fake in scripted test mode (on every platform), the real
/// per-user key on Windows, nothing elsewhere (Linux keeps the `.desktop` file its packages install).
pub fn for_process(script: bool) -> Option<Arc<dyn Registry>> {
    if script {
        return Some(Arc::new(FakeRegistry::default()));
    }
    #[cfg(windows)]
    {
        Some(Arc::new(WindowsRegistry))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// An in-memory registry that records what was asked of it.
#[derive(Default)]
pub struct FakeRegistry {
    inner: Mutex<FakeInner>,
}

#[derive(Default)]
struct FakeInner {
    command: Option<String>,
    calls: Vec<String>,
    fail: bool,
}

impl FakeRegistry {
    /// A registry that already holds `command`.
    pub fn with_command(command: &str) -> FakeRegistry {
        FakeRegistry { inner: Mutex::new(FakeInner { command: Some(command.to_string()), ..Default::default() }) }
    }

    /// A registry whose every call fails (nothing is written).
    pub fn failing() -> FakeRegistry {
        FakeRegistry { inner: Mutex::new(FakeInner { fail: true, ..Default::default() }) }
    }

    /// `"register <exe>"` and `"unregister"`, in order.
    pub fn calls(&self) -> Vec<String> {
        self.inner.lock().map(|i| i.calls.clone()).unwrap_or_default()
    }

    fn denied() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, "the fake registry refuses")
    }
}

impl Registry for FakeRegistry {
    fn recorded(&self) -> Option<Vec<String>> {
        Some(self.calls())
    }

    fn command(&self) -> std::io::Result<Option<String>> {
        let i = self.inner.lock().map_err(|_| Self::denied())?;
        if i.fail {
            return Err(Self::denied());
        }
        Ok(i.command.clone())
    }

    fn register(&self, exe: &Path) -> std::io::Result<()> {
        let mut i = self.inner.lock().map_err(|_| Self::denied())?;
        if i.fail {
            return Err(Self::denied());
        }
        i.calls.push(format!("register {}", exe.display()));
        i.command = Some(command_line(exe)?);
        Ok(())
    }

    fn unregister(&self) -> std::io::Result<()> {
        let mut i = self.inner.lock().map_err(|_| Self::denied())?;
        if i.fail {
            return Err(Self::denied());
        }
        i.calls.push("unregister".into());
        i.command = None;
        Ok(())
    }
}

/// The real registry: `HKEY_CURRENT_USER\Software\Classes\ferrum`. Only on Windows. Cannot be built
/// or run on another platform; the Windows checklist covers it.
#[cfg(windows)]
pub struct WindowsRegistry;

#[cfg(windows)]
impl WindowsRegistry {
    fn hkcu() -> winreg::RegKey {
        winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
    }
}

#[cfg(windows)]
impl Registry for WindowsRegistry {
    fn command(&self) -> std::io::Result<Option<String>> {
        let path = format!(r"{KEY}\shell\open\command");
        match Self::hkcu().open_subkey(path) {
            Ok(k) => match k.get_value::<String, _>("") {
                Ok(v) => Ok(Some(v)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn register(&self, exe: &Path) -> std::io::Result<()> {
        let command = command_line(exe)?;
        let hkcu = Self::hkcu();
        let (root, _) = hkcu.create_subkey(KEY)?;
        root.set_value("", &KEY_TEXT)?;
        root.set_value("URL Protocol", &"")?;
        let (icon, _) = hkcu.create_subkey(format!(r"{KEY}\DefaultIcon"))?;
        icon.set_value("", &icon_value(exe))?;
        let (cmd, _) = hkcu.create_subkey(format!(r"{KEY}\shell\open\command"))?;
        cmd.set_value("", &command)?;
        Ok(())
    }

    fn unregister(&self) -> std::io::Result<()> {
        match Self::hkcu().delete_subkey_all(KEY) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe() -> PathBuf {
        PathBuf::from(r"C:\Users\me\AppData\Local\Programs\Ferrum\ferrum.exe")
    }

    #[test]
    fn apply_registers_only_when_the_command_differs() {
        let reg = FakeRegistry::default();
        assert!(apply(&reg, true, &exe()).unwrap(), "nothing there: written");
        assert_eq!(reg.calls(), vec![format!("register {}", exe().display())]);
        assert!(!apply(&reg, true, &exe()).unwrap(), "already right: not written again");
        assert!(!apply(&reg, true, &PathBuf::from(r"c:\users\me\appdata\local\programs\ferrum\FERRUM.EXE")).unwrap(), "the same program by case");
        assert_eq!(reg.calls().len(), 1);
        // another program's command is replaced by this one's
        let other = FakeRegistry::with_command(r#""D:\other\ferrum.exe" --open-url "%1""#);
        assert!(apply(&other, true, &exe()).unwrap());
        assert_eq!(other.command().unwrap().unwrap(), command_line(&exe()).unwrap());
        assert_eq!(other.calls().len(), 1);
    }

    #[test]
    fn apply_unregisters() {
        let reg = FakeRegistry::default();
        apply(&reg, true, &exe()).unwrap();
        assert!(apply(&reg, false, &exe()).unwrap());
        assert_eq!(reg.calls().last().map(String::as_str), Some("unregister"));
        assert_eq!(reg.command().unwrap(), None);
        // nothing to remove: nothing is asked of the registry
        assert!(!apply(&reg, false, &exe()).unwrap());
        assert_eq!(reg.calls().len(), 2);
    }

    #[test]
    fn apply_removes_only_a_key_this_build_wrote() {
        // another installation's key, or one a different tool wrote: left alone
        for stored in [r#""D:\other\ferrum.exe" --open-url "%1""#, r#"C:\x\handler.exe "%1""#, ""] {
            let reg = FakeRegistry::with_command(stored);
            assert!(!apply(&reg, false, &exe()).unwrap(), "{stored}");
            assert!(reg.calls().is_empty(), "{stored}");
            assert_eq!(reg.command().unwrap().as_deref(), Some(stored));
        }
        // the installer's own command for this very program is ours to remove (accepted)
        let msi = FakeRegistry::with_command(&command_line(&exe()).unwrap());
        assert!(apply(&msi, false, &exe()).unwrap());
    }

    #[test]
    fn apply_reports_a_registry_error() {
        let reg = FakeRegistry::failing();
        assert!(apply(&reg, true, &exe()).is_err());
        assert!(apply(&reg, false, &exe()).is_err());
        assert!(reg.calls().is_empty(), "nothing recorded as written");
        assert!(command_line(Path::new(r#"C:\a"b\ferrum.exe"#)).is_err(), "a path with a quote is never written");
    }

    /// The arguments of a command line as the C runtime of Windows (and `CommandLineToArgvW` for the
    /// cases here) reads them: spaces split outside quotes, a quote toggles, a backslash before a quote
    /// escapes it.
    fn split_windows(cmd: &str) -> Vec<String> {
        let (mut out, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
        let mut chars = cmd.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let mut n = 1;
                    while chars.peek() == Some(&'\\') {
                        chars.next();
                        n += 1;
                    }
                    if chars.peek() == Some(&'"') {
                        cur.push_str(&"\\".repeat(n / 2));
                        if n % 2 == 1 {
                            chars.next();
                            cur.push('"');
                        }
                    } else {
                        cur.push_str(&"\\".repeat(n));
                    }
                    any = true;
                }
                '"' => {
                    quoted = !quoted;
                    any = true;
                }
                c if c.is_whitespace() && !quoted => {
                    if any {
                        out.push(std::mem::take(&mut cur));
                        any = false;
                    }
                }
                c => {
                    cur.push(c);
                    any = true;
                }
            }
        }
        if any {
            out.push(cur);
        }
        out
    }

    const LINK: &str = "ferrum://collab/join?v=1&s=aaaaaaaaaaaaaaaaaaaaaaaaaa&k=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&p=4000&a=192.168.1.20&n=proj";

    fn args_for(link: &str) -> Vec<String> {
        let cmd = command_line(&exe()).unwrap().replace("%1", link);
        split_windows(&cmd).into_iter().skip(1).collect()
    }

    #[test]
    fn the_link_is_one_argument_the_parser_reads() {
        // the shape of the registered command
        let c = command_line(&exe()).unwrap();
        assert_eq!(c, r#""C:\Users\me\AppData\Local\Programs\Ferrum\ferrum.exe" --open-url "%1""#);
        let whole = split_windows(&c.replace("%1", LINK));
        assert_eq!(whole, vec![exe().to_string_lossy().into_owned(), "--open-url".into(), LINK.into()]);
        // and `--open-url <link>` is what the argument parser accepts
        let (raw, rest) = crate::collab::url::split_url_arg(args_for(LINK));
        assert!(matches!(raw, Some(crate::collab::url::RawUrl::Url(ref u)) if u == LINK));
        assert!(rest.is_empty());
        // a link that tries to break out of the quotes adds arguments: the parser refuses the whole line
        for evil in [r#"ferrum://x" --run-routine abc "#, r#"ferrum://x" "ferrum://y"#, r#"ferrum://x" --join "#, "x\" --open-url \"ferrum://y"] {
            let (raw, rest) = crate::collab::url::split_url_arg(args_for(evil));
            assert!(matches!(raw, Some(crate::collab::url::RawUrl::Refused(_))), "{evil}: {raw:?}");
            assert!(rest.is_empty(), "{evil}");
        }
    }

    /// A quick on then off ends with the key off, never the other way round.
    #[test]
    fn a_quick_on_then_off_ends_off() {
        let reg = Arc::new(FakeRegistry::default());
        for _ in 0..20 {
            sync(reg.clone(), true, exe());
            sync(reg.clone(), false, exe());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline && Arc::strong_count(&reg) > 1 {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(reg.command().unwrap(), None, "{:?}", reg.calls());
        }
    }

    #[test]
    fn the_registry_of_a_scripted_run_is_the_fake_on_every_platform() {
        let reg = for_process(true).expect("a fake");
        assert!(reg.command().unwrap().is_none());
        assert!(reg.recorded().is_some(), "it records: a real registry would not");
        assert!(FakeRegistry::default().recorded().is_some());
    }
}
