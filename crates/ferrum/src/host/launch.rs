//! Pure decisions about opening remote folders: command-line forms, `\\wsl$` paths and the
//! `/mnt/<drive>` warning (unit-tested on every platform).

use super::Authority;
use ferrum_remote::RemotePath;

/// What the command line asked for: `--remote wsl+Ubuntu /home/me/proj` or
/// `--folder-uri vscode-remote://wsl+Ubuntu/home/me/proj` (also `ferrum-remote://`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteArg {
    pub authority: Authority,
    /// The folder (absolute Linux path); `None`: connect without a folder.
    pub folder: Option<RemotePath>,
}

/// Parse `--remote <authority> [<path>]`. `path` must be an absolute Linux path.
pub fn parse_remote(authority: &str, path: Option<&str>) -> Result<RemoteArg, String> {
    let a = Authority::parse(authority).ok_or_else(|| format!("unknown remote '{authority}' (expected wsl+<distro>, ssh-remote+<host> or attached-container+<hex>)"))?;
    let folder = match path {
        None => None,
        Some(p) if p.starts_with('/') => Some(RemotePath::parse(p).map_err(|e| format!("bad remote path: {e}"))?),
        Some(p) => return Err(format!("the remote path must be an absolute Linux path, got '{p}'")),
    };
    Ok(RemoteArg { authority: a, folder })
}

/// Parse `vscode-remote://wsl+Ubuntu/home/me/proj` (percent-encoded path, as VS Code writes
/// it; `wsl%2BUbuntu` authorities too).
pub fn parse_folder_uri(uri: &str) -> Result<RemoteArg, String> {
    let rest = ["vscode-remote://", "ferrum-remote://"]
        .iter()
        .find_map(|s| uri.strip_prefix(s))
        .ok_or_else(|| format!("not a remote folder URI: '{uri}'"))?;
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let auth = percent_decode(auth).ok_or("bad percent-encoding in the URI")?;
    let auth = String::from_utf8(auth).map_err(|_| "the URI authority is not UTF-8")?;
    let path = if path.is_empty() { None } else { Some(percent_decode(path).ok_or("bad percent-encoding in the URI")?) };
    let a = Authority::parse(&auth).ok_or_else(|| format!("unknown remote '{auth}' (expected wsl+<distro>, ssh-remote+<host> or attached-container+<hex>)"))?;
    let folder = match path {
        None => None,
        Some(b) => Some(RemotePath::from_bytes(b).map_err(|e| format!("bad remote path: {e}"))?),
    };
    Ok(RemoteArg { authority: a, folder })
}

fn percent_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(h, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// The path part of a `wsl+<distro>:<path>` key (`remote_key` percent-encodes `%`, spaces
/// and non-printable bytes) back to the path.
pub fn percent_decoded_path(key_path: &str) -> Option<RemotePath> {
    let b = percent_decode(key_path)?;
    RemotePath::from_bytes(b).ok().filter(RemotePath::is_absolute)
}

/// Pull the remote options out of the command line (`--remote A [P]`, `--folder-uri U`).
/// Returns the remote request (if any) and the remaining arguments.
pub fn take_remote_args(args: Vec<String>) -> Result<(Option<RemoteArg>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut remote = None;
    let mut it = args.into_iter().peekable();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--remote" => {
                let auth = it.next().ok_or("--remote needs an authority (wsl+<distro>, ssh-remote+<host>, attached-container+<hex>)")?;
                let path = match it.peek() {
                    Some(p) if !p.starts_with("--") => it.next(),
                    _ => None,
                };
                remote = Some(parse_remote(&auth, path.as_deref())?);
            }
            "--folder-uri" => {
                let u = it.next().ok_or("--folder-uri needs a URI")?;
                remote = Some(parse_folder_uri(&u)?);
            }
            _ => out.push(a),
        }
    }
    Ok((remote, out))
}

/// The user's standing answer to "this folder is in WSL: reopen it there?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UncPref {
    Ask,
    Always,
    Never,
}

impl UncPref {
    pub fn from_state(s: Option<&str>) -> UncPref {
        match s {
            Some("always") => UncPref::Always,
            Some("never") => UncPref::Never,
            _ => UncPref::Ask,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UncAction {
    /// Not a WSL share path: open normally.
    OpenLocal,
    /// Ask (notification with buttons); the folder opens locally meanwhile.
    Ask { distro: String, linux: RemotePath },
    /// Reopen in WSL without asking (the user chose "Always").
    Reopen { distro: String, linux: RemotePath },
}

/// Decide what opening the Windows path `win` should do.
pub fn unc_action(win: &str, pref: UncPref) -> UncAction {
    let Some((distro, linux)) = wsl_location(win) else { return UncAction::OpenLocal };
    match pref {
        UncPref::Ask => UncAction::Ask { distro, linux },
        UncPref::Always => UncAction::Reopen { distro, linux },
        UncPref::Never => UncAction::OpenLocal,
    }
}

/// The WSL distribution and Linux path of a Windows path that lies inside a distro, in
/// every spelling Windows accepts: `\\wsl$\<distro>\...`, `\\wsl.localhost\<distro>\...`,
/// the `\\?\UNC\` forms of both, forward or back slashes, any letter case, and a drive
/// letter mapped to one of those shares (resolved by `ferrum_platform::paths::
/// unmap_network_drive`, Windows only). `None` for anything else.
pub fn wsl_location(win: &str) -> Option<(String, RemotePath)> {
    let direct = |w: &str| {
        let distro = ferrum_remote::path::wsl_unc_distro(w)?;
        if !super::valid_distro_name(&distro) {
            return None;
        }
        let linux = ferrum_remote::path::windows_to_wsl(w, &distro, "/mnt/")?;
        Some((distro, linux))
    };
    direct(win).or_else(|| direct(&ferrum_platform::paths::unmap_network_drive(win)?))
}

/// The terminal a local window opens for a folder inside a distro: that distro's shell at
/// the folder (`wsl.exe -d <distro> --cd <linux path>`), unless the user chose a Windows
/// shell or profile explicitly. Pure: `system32` is `%SystemRoot%\System32`.
pub fn wsl_folder_shell(folder: &str, explicit_windows_shell: bool, system32: &str) -> Option<(String, Vec<String>, String)> {
    if explicit_windows_shell {
        return None;
    }
    let (distro, linux) = wsl_location(folder)?;
    let program = ferrum_platform::winpath::join(system32, "wsl.exe");
    Some((program, vec!["-d".into(), distro.clone(), "--cd".into(), linux.display().into_owned()], format!("{distro} (WSL)")))
}

/// The warning for a WSL workspace on a Windows drive (`/mnt/c/...` through 9p): file
/// access is slow and file watching does not see changes made from Windows.
pub fn mnt_warning(folder: &RemotePath, automount_root: &str) -> Option<String> {
    let root = format!("{}/", automount_root.trim_end_matches('/'));
    let s = folder.display();
    let rest = s.strip_prefix(&root)?;
    let drive = rest.split('/').next()?;
    if drive.len() != 1 || !drive.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    Some(format!(
        "This folder is on the Windows drive {}: (mounted at {root}{drive}). File access across that boundary is slow \
         and changes made from Windows may not be detected. For the best experience move the project into the Linux \
         file system (e.g. under ~), or open it in a local window.",
        drive.to_ascii_uppercase()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rp(s: &str) -> RemotePath {
        RemotePath::parse(s).unwrap()
    }

    /// Every spelling of a folder inside a distro is recognised (drive mappings are resolved
    /// by the platform layer on Windows only: off Windows a drive path is never WSL).
    #[test]
    fn wsl_locations_in_every_spelling() {
        let want = Some(("Ubuntu".to_string(), rp("/home/me/proj")));
        for p in [
            r"\\wsl$\Ubuntu\home\me\proj",
            r"\\wsl.localhost\Ubuntu\home\me\proj",
            r"\\WSL.LOCALHOST\Ubuntu\home\me\proj",
            r"\\Wsl$\Ubuntu\home\me\proj\",
            "//wsl.localhost/Ubuntu/home/me/proj",
            r"\\?\UNC\wsl.localhost\Ubuntu\home\me\proj",
            r"\\?\unc\wsl$\Ubuntu\home\me\proj",
        ] {
            assert_eq!(wsl_location(p), want, "{p}");
        }
        for p in [r"C:\Users\me\proj", r"\\server\share\proj", r"\\wsl$\", r"\\wsl.localhost\bad name\x", "/home/me/proj"] {
            assert_eq!(wsl_location(p), None, "{p}");
        }
        if cfg!(not(windows)) {
            assert_eq!(wsl_location(r"Z:\home\me\proj"), None);
        }
    }

    /// The default terminal of a Windows window on a WSL folder: that distro's shell at the
    /// translated Linux path, `wsl.exe` from System32; an explicit Windows shell setting wins.
    #[test]
    fn wsl_folder_default_terminal() {
        let (prog, args, name) = wsl_folder_shell(r"\\wsl.localhost\Ubuntu\home\me\my proj", false, r"C:\Windows\System32").unwrap();
        assert_eq!(prog, r"C:\Windows\System32\wsl.exe");
        assert_eq!(args, vec!["-d", "Ubuntu", "--cd", "/home/me/my proj"]);
        assert_eq!(name, "Ubuntu (WSL)");
        assert_eq!(wsl_folder_shell(r"\\wsl.localhost\Ubuntu\home\me\proj", true, r"C:\Windows\System32"), None);
        assert_eq!(wsl_folder_shell(r"C:\Users\me\proj", false, r"C:\Windows\System32"), None);
        // The arguments reach CreateProcess quoted by the platform's argument quoting.
        assert_eq!(ferrum_platform::quote::msvcrt_arg("/home/me/my proj"), "\"/home/me/my proj\"");
    }

    #[test]
    fn remote_and_uri_arguments() {
        let a = parse_remote("wsl+Ubuntu", Some("/home/me/proj")).unwrap();
        assert_eq!(a, RemoteArg { authority: Authority::Wsl(Some("Ubuntu".into())), folder: Some(rp("/home/me/proj")) });
        assert_eq!(parse_remote("wsl", None).unwrap().authority, Authority::Wsl(None));
        assert!(parse_remote("wsl+Ubuntu", Some("proj")).is_err());
        assert!(parse_remote("ssh+host", None).is_err());
        assert!(parse_remote("wsl+bad name", None).is_err());
        assert!(parse_remote("wsl+a;rm", None).is_err());
        assert_eq!(parse_remote("test+direct", Some("/tmp/x")).unwrap().authority, Authority::Test("direct".into()));
        assert_eq!(parse_remote("test+direct:Ubuntu", None).unwrap().authority, Authority::Test("Ubuntu".into()));
        let u = parse_folder_uri("vscode-remote://wsl+Ubuntu-24.04/home/me/my%20proj").unwrap();
        assert_eq!(u.authority, Authority::Wsl(Some("Ubuntu-24.04".into())));
        assert_eq!(u.folder, Some(rp("/home/me/my proj")));
        let u = parse_folder_uri("vscode-remote://wsl%2BDebian/srv/x").unwrap();
        assert_eq!(u.authority, Authority::Wsl(Some("Debian".into())));
        assert_eq!(parse_folder_uri("vscode-remote://wsl+Debian").unwrap().folder, None);
        assert!(parse_folder_uri("file:///home").is_err());
        assert!(parse_folder_uri("vscode-remote://wsl+D/a%zz").is_err());
        assert!(parse_folder_uri("vscode-remote://wsl+D/a%00b").is_err());
        let (r, rest) = take_remote_args(vec!["--remote".into(), "wsl+U".into(), "/p".into(), "--no-render".into()]).unwrap();
        assert_eq!(r.unwrap().folder, Some(rp("/p")));
        assert_eq!(rest, vec!["--no-render".to_string()]);
        let (r, rest) = take_remote_args(vec!["--remote".into(), "wsl+U".into(), "--script".into(), "s".into()]).unwrap();
        assert_eq!(r.unwrap().folder, None);
        assert_eq!(rest.len(), 2);
        assert!(take_remote_args(vec!["--remote".into()]).is_err());
        let (r, rest) = take_remote_args(vec!["a.txt".into()]).unwrap();
        assert!(r.is_none() && rest == vec!["a.txt".to_string()]);
    }

    /// `--remote ssh-remote+<host>` / `attached-container+<hex>` and their `vscode-remote://`
    /// URIs; option-like or malformed names are refused before anything runs.
    #[test]
    fn ssh_and_container_arguments() {
        let hex = ferrum_remote::launcher::hex_encode;
        let a = parse_remote("ssh-remote+me@box.example", Some("/srv/app")).unwrap();
        assert_eq!(a, RemoteArg { authority: Authority::Ssh("me@box.example".into()), folder: Some(rp("/srv/app")) });
        let u = parse_folder_uri("vscode-remote://ssh-remote+devbox/home/me/my%20proj").unwrap();
        assert_eq!((u.authority, u.folder), (Authority::Ssh("devbox".into()), Some(rp("/home/me/my proj"))));
        let u = parse_folder_uri("vscode-remote://ssh-remote%2Bdevbox/x").unwrap();
        assert_eq!(u.authority, Authority::Ssh("devbox".into()));
        // VS Code's hex-encoded JSON form of an SSH authority.
        let u = parse_folder_uri(&format!("vscode-remote://ssh-remote+{}/x", hex(r#"{"hostName":"10.0.0.5","user":"me"}"#))).unwrap();
        assert_eq!(u.authority, Authority::Ssh("me@10.0.0.5".into()));
        for bad in ["ssh-remote+-oProxyCommand=sh", "ssh-remote+", "ssh-remote+a b", "ssh-remote+h:22", "ssh-remote+a;b"] {
            assert!(parse_remote(bad, None).is_err(), "{bad}");
        }
        let c = parse_remote(&format!("attached-container+{}", hex("web")), Some("/work")).unwrap();
        assert_eq!(c.authority, Authority::Container { name: "web".into(), user: None });
        let c = parse_folder_uri(&format!("vscode-remote://attached-container+{}/workspaces/app", hex(r#"{"containerName":"/web"}"#))).unwrap();
        assert_eq!((c.authority, c.folder), (Authority::Container { name: "web".into(), user: None }, Some(rp("/workspaces/app"))));
        for bad in [format!("attached-container+{}", hex("--privileged")), "attached-container+web".into(), "attached-container+zz".into()] {
            assert!(parse_remote(&bad, None).is_err(), "{bad}");
        }
        // Keys and labels.
        let mut h = super::super::RemoteHost::new(Authority::Ssh("devbox".into()), None);
        assert_eq!(h.key_prefix(), "ssh-remote+devbox");
        assert_eq!(h.label(), "SSH: devbox");
        assert_eq!(h.key_of(&rp("/home/me/a b")), "ssh-remote+devbox:/home/me/a%20b");
        assert!(super::super::valid_key_prefix("ssh-remote+devbox") && !super::super::valid_key_prefix("ssh-remote+-x"));
        h = super::super::RemoteHost::new(Authority::Container { name: "web".into(), user: Some("node".into()) }, None);
        assert_eq!(h.key_prefix(), "attached-container+776562");
        assert_eq!(h.label(), "Container: web");
        assert_eq!(Authority::parse(&h.key_prefix()), Some(Authority::Container { name: "web".into(), user: None }));
        assert_eq!(Authority::label_of_prefix("attached-container+776562"), "Container: web");
        assert_eq!(Authority::label_of_prefix("wsl+Ubuntu"), "WSL: Ubuntu");
        assert_eq!(Authority::label_of_prefix("test+Ubuntu"), "WSL: Ubuntu");
        assert_eq!(crate::trust::split_remote_key("ssh-remote+me@box:/srv"), Some(("ssh-remote+me@box", "/srv")));
        assert_eq!(crate::trust::split_remote_key("attached-container+776562:/w"), Some(("attached-container+776562", "/w")));
        assert_eq!(crate::trust::split_remote_key("ssh-remote+-oX:/srv"), None);
        assert!(crate::journal::is_remote_key("ssh-remote+box:/a") && crate::journal::is_remote_key("attached-container+776562:/a"));
        assert_eq!(crate::journal::remote_key_label("ssh-remote+box:/a"), "SSH: box");
    }

    #[test]
    fn wsl_share_paths() {
        assert_eq!(
            unc_action(r"\\wsl$\Ubuntu\home\me\proj", UncPref::Ask),
            UncAction::Ask { distro: "Ubuntu".into(), linux: rp("/home/me/proj") }
        );
        assert_eq!(
            unc_action(r"\\wsl.localhost\Ubuntu-24.04\srv", UncPref::Always),
            UncAction::Reopen { distro: "Ubuntu-24.04".into(), linux: rp("/srv") }
        );
        assert_eq!(unc_action(r"\\wsl$\Ubuntu\home", UncPref::Never), UncAction::OpenLocal);
        assert_eq!(unc_action(r"C:\Users\me\proj", UncPref::Ask), UncAction::OpenLocal);
        assert_eq!(unc_action(r"\\server\share\x", UncPref::Ask), UncAction::OpenLocal);
        assert_eq!(unc_action("/home/me/proj", UncPref::Ask), UncAction::OpenLocal);
        assert_eq!(UncPref::from_state(Some("always")), UncPref::Always);
        assert_eq!(UncPref::from_state(None), UncPref::Ask);
    }

    #[test]
    fn mnt_warning_only_for_windows_drives() {
        assert!(mnt_warning(&rp("/mnt/c/Users/me/proj"), "/mnt/").unwrap().contains("drive C:"));
        assert!(mnt_warning(&rp("/mnt/d"), "/mnt/").is_some());
        assert!(mnt_warning(&rp("/win/e/src"), "/win").is_some());
        assert!(mnt_warning(&rp("/mnt/wslg/x"), "/mnt/").is_none());
        assert!(mnt_warning(&rp("/mnt/data/x"), "/mnt/").is_none());
        assert!(mnt_warning(&rp("/home/me/mnt/c/x"), "/mnt/").is_none());
        assert!(mnt_warning(&rp("/home/me/proj"), "/mnt/").is_none());
        assert!(mnt_warning(&rp("/mnt/c/x"), "/win/").is_none());
    }
}
