//! The `ferrum://` URL handler. The installers register
//! `ferrum --open-url <url>` for the scheme (Windows: `HKCU\Software\Classes\ferrum`;
//! Linux: `ferrum-url-handler.desktop` with `MimeType=x-scheme-handler/ferrum`). Whatever
//! a browser or another program hands over is untrusted:
//!
//! * the command line must end with exactly `--open-url <url>` and name `--open-url` once,
//!   so text that breaks out of the registered command's quoting (`"%1"`) cannot add
//!   arguments of its own (`--script`, a folder, a second URL): any extra argument after
//!   the URL, or a second `--open-url`, refuses the whole command line;
//! * a `ferrum://` argument anywhere else is refused, never taken as a path;
//! * the URL must be a valid invite link ([`ferrum_collab::invite::Invite::parse`], which
//!   validates every field and refuses spaces, quotes and control characters), spelled
//!   `ferrum://collab/join?...`;
//! * a valid link never joins by itself: the window opens the join prompt prefilled with
//!   it (the user presses Enter), and the host still approves.

/// What the command line asked of the URL handler.
#[derive(Clone, PartialEq, Eq)]
pub enum UrlArg {
    /// A valid invite link: show the join prompt with it.
    Join(String),
    /// Something else: the window says so (the text never contains the URL).
    Refused(&'static str),
    /// Collaboration is switched off: the link was not looked at (not even parsed) and is not
    /// kept. The window says which feature the link needs and nothing else.
    Off,
}

/// The command line's `--open-url` before anything is known about the link: its shape was
/// checked (see [`take_url_arg`]), its contents were not. [`RawUrl::examine`] decides.
#[derive(Clone, PartialEq, Eq)]
pub enum RawUrl {
    Url(String),
    Refused(&'static str),
}

impl std::fmt::Debug for RawUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RawUrl::Url(_) => f.write_str("Url(<redacted>)"),
            RawUrl::Refused(why) => write!(f, "Refused({why:?})"),
        }
    }
}

impl RawUrl {
    /// With Collaboration off the link is dropped unread ([`UrlArg::Off`]); with it on, the
    /// link is validated as an invite.
    pub fn examine(self, collaboration_on: bool) -> UrlArg {
        match self {
            RawUrl::Refused(_) if !collaboration_on => UrlArg::Off,
            RawUrl::Refused(why) => UrlArg::Refused(why),
            RawUrl::Url(_) if !collaboration_on => UrlArg::Off,
            RawUrl::Url(url) => {
                let ok = url.starts_with("ferrum://collab/join?") && ferrum_collab::invite::Invite::parse(&url).is_ok();
                if ok { UrlArg::Join(url) } else { UrlArg::Refused(NOT_A_LINK) }
            }
        }
    }
}

impl std::fmt::Debug for UrlArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UrlArg::Join(_) => f.write_str("Join(<redacted>)"),
            UrlArg::Refused(why) => write!(f, "Refused({why:?})"),
            UrlArg::Off => f.write_str("Off"),
        }
    }
}

pub const NOT_A_LINK: &str = "This is not a collaboration session link.";
pub const BAD_ARGS: &str = "A ferrum:// link was opened together with other arguments; it was ignored.";

/// The link of `--join <value>`. `--join -` reads it from the first line of `stdin` (a
/// window that joins in a new window passes it so: a command line is readable by other
/// users of the machine, and an environment variable would reach every child process). At most 4 KiB are read.
pub fn join_value(value: String, stdin: impl std::io::Read) -> Option<String> {
    use std::io::BufRead;
    if value != "-" {
        return Some(value);
    }
    let mut line = String::new();
    std::io::BufReader::new(stdin.take(4096)).read_line(&mut line).ok()?;
    let l = line.trim().to_string();
    (!l.is_empty()).then_some(l)
}

fn is_url(a: &str) -> bool {
    a.trim_start().get(..9).is_some_and(|p| p.eq_ignore_ascii_case("ferrum://"))
}

/// Takes `--open-url <url>` (and any stray `ferrum://` argument) out of `args`. When the
/// command line is not well formed, nothing of it is kept.
pub fn take_url_arg(args: Vec<String>) -> (Option<UrlArg>, Vec<String>) {
    let (raw, rest) = split_url_arg(args);
    (raw.map(|r| r.examine(true)), rest)
}

/// [`take_url_arg`] up to the point where the link's contents would be read: only the shape of
/// the command line is checked here, so that the caller can learn whether Collaboration is on
/// before the link is parsed.
pub fn split_url_arg(args: Vec<String>) -> (Option<RawUrl>, Vec<String>) {
    let flags = args.iter().filter(|a| a.as_str() == "--open-url").count();
    // (`--join <link>` is the command line's own way to join and takes a link as its value.)
    let stray = args.iter().enumerate().any(|(i, a)| is_url(a) && !(i > 0 && (args[i - 1] == "--open-url" || args[i - 1] == "--join")));
    if flags == 0 && !stray {
        return (None, args);
    }
    let n = args.len();
    let well_formed = flags == 1 && n >= 2 && args[n - 2] == "--open-url" && !stray && !args.iter().any(|a| a == "--join");
    if !well_formed {
        return (Some(RawUrl::Refused(BAD_ARGS)), Vec::new());
    }
    let mut rest = args;
    let url = rest.pop().unwrap_or_default();
    rest.pop();
    (Some(RawUrl::Url(url.trim().to_string())), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "ferrum://collab/join?v=1&s=aaaaaaaaaaaaaaaaaaaaaaaaaa&k=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&p=4000&a=192.168.1.20&n=proj";

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_link_of_these_tests_is_valid() {
        assert!(ferrum_collab::invite::Invite::parse(LINK).is_ok());
    }

    #[test]
    fn no_url_leaves_the_arguments_alone() {
        assert_eq!(take_url_arg(v(&["--new-window", "a.rs"])), (None, v(&["--new-window", "a.rs"])));
        assert_eq!(take_url_arg(v(&["--join", LINK])), (None, v(&["--join", LINK])), "the command line's own --join");
    }

    #[test]
    fn with_collaboration_off_the_link_is_never_read() {
        for a in [v(&["--open-url", LINK]), v(&["--open-url", "ferrum://collab/join?<b>"]), v(&["--open-url", LINK, "--script", "x"])] {
            let (raw, _) = split_url_arg(a);
            assert_eq!(raw.unwrap().examine(false), UrlArg::Off);
        }
        // control: with it on the same link is a join prompt
        let (raw, _) = split_url_arg(v(&["--open-url", LINK]));
        assert_eq!(raw.unwrap().examine(true), UrlArg::Join(LINK.into()));
    }

    #[test]
    fn a_valid_link_is_a_join_prompt() {
        assert_eq!(take_url_arg(v(&["--open-url", LINK])), (Some(UrlArg::Join(LINK.into())), vec![]));
        // Arguments before it (only the registered command or a test harness puts them there).
        assert_eq!(take_url_arg(v(&["--script", "s.txt", "--open-url", LINK])), (Some(UrlArg::Join(LINK.into())), v(&["--script", "s.txt"])));
    }

    #[test]
    fn injected_arguments_refuse_everything() {
        // `"ferrum.exe" --open-url "%1"` with %1 = `<link>" --script "evil` and the like.
        for a in [
            v(&["--open-url", LINK, "--script", "evil"]),
            v(&["--open-url", "x", "--script", "evil", "--open-url", LINK]),
            v(&["--open-url", LINK, "/home/me/folder"]),
            v(&["--open-url"]),
            v(&[LINK]),
            v(&["a.rs", "FERRUM://collab/join?x"]),
            v(&["--join", LINK, "--open-url", LINK]),
        ] {
            let (u, rest) = take_url_arg(a.clone());
            assert_eq!(u, Some(UrlArg::Refused(BAD_ARGS)), "{a:?}");
            assert!(rest.is_empty(), "{a:?}: nothing of it is used");
        }
    }

    #[test]
    fn other_urls_are_refused() {
        for u in [
            "ferrum://collab/other?v=1".to_string(),
            "ferrum://evil".to_string(),
            format!("{LINK}\" --script \"x"),
            format!("{LINK} --script x"),
            LINK.replace("ferrum://", "FERRUM://"),
            format!("{LINK}&k=BBBB"),
            "https://example.com".to_string(),
        ] {
            assert_eq!(take_url_arg(v(&["--open-url", &u])).0, Some(UrlArg::Refused(NOT_A_LINK)), "{u}");
        }
    }

    /// The new window's command line and environment never carry the link;
    /// it reads it from its stdin.
    #[test]
    fn a_new_window_gets_the_link_on_its_stdin() {
        let cmd = crate::collab::guest::join_command("/bin/ferrum".into());
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, ["--join", "-"]);
        assert!(!cmd.get_envs().any(|(_, v)| v.is_some_and(|v| v.to_string_lossy().contains("k="))));
        assert_eq!(join_value("-".into(), format!("{LINK}\n").as_bytes()), Some(LINK.into()));
        assert_eq!(join_value("-".into(), &b""[..]), None);
        assert_eq!(join_value(LINK.into(), &b"other"[..]), Some(LINK.into()));
    }

    #[test]
    fn debug_never_shows_the_link() {
        assert!(!format!("{:?}", UrlArg::Join(LINK.into())).contains("k="));
    }
}
