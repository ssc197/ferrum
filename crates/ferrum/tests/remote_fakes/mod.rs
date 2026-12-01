//! A fake `ssh` and a fake `docker` for the launcher end-to-end tests: put on the app's
//! `PATH` (Ferrum's program policy resolves `ssh` / `docker` there), they log their argv and
//! run the remote command on THIS machine as the "remote user" (`HOME` =
//! `$FAKE_REMOTE_HOME`), the way sshd / `docker exec` would. Nothing touches the user's
//! real `~/.ssh`, real hosts or a real Docker daemon.
//!
//! Fake ssh: options up to `--` (`-o`, `-O exit`, `-T`); the destination; the command string
//! is run by `sh -c` (a quoted program is `exec`ed, so the server is the process ssh's pid
//! names). `FAKE_SSH_NEED_SIGNIN=<marker>`: until the marker exists, a `BatchMode=yes`
//! connection fails with "Permission denied" (255) and an interactive one asks for a
//! password on its terminal (`secret`), then creates the marker. `FAKE_SSH_REFUSE=1`:
//! "Connection refused". `FAKE_REMOTE_PATH`: prepended to the remote PATH (a fake `uname`).
//! Fake docker: `ps` lists one container `devbox`; `exec -i [-u u] --
//! devbox argv...` runs argv.
//!
//! Collaboration: `-W <host:port>` pipes stdio to that address and
//! `-N -R 127.0.0.1:0:<host:port>` listens on a fresh port, prints ssh's "Allocated port"
//! line and forwards to `<host:port>`, both through `$FAKE_NETCAT` (the test binary
//! `ferrum-fake-netcat`), after the same authentication checks.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

pub const HOST: &str = "devbox";
pub const CONTAINER: &str = "devbox";

const FAKE_SSH: &str = r#"#!/bin/sh
log="${FAKE_REMOTE_LOG:-/dev/null}"
{ printf 'ssh'; for a in "$@"; do printf ' [%s]' "$(printf '%s' "$a" | tr '\n' ' ')"; done; printf '\n'; } >> "$log"
batch=0
exitreq=0
fwd=
rfwd=
while [ $# -gt 0 ]; do
  case "$1" in
    --) shift; break;;
    -o) [ "$2" = BatchMode=yes ] && batch=1; shift 2;;
    -O) [ "$2" = exit ] && exitreq=1; shift 2;;
    -W) fwd="$2"; shift 2;;
    -R) rfwd="$2"; shift 2;;
    -T|-N) shift;;
    -*) echo "fake ssh: unexpected option $1" >&2; exit 255;;
    *) echo "fake ssh: destination before --: $1" >&2; exit 255;;
  esac
done
host="$1"
shift
[ "$exitreq" = 1 ] && exit 0
case "$host" in -*|'') echo "fake ssh: bad destination '$host'" >&2; exit 255;; esac
if [ -n "${FAKE_SSH_REFUSE:-}" ]; then echo "ssh: connect to host $host port 22: Connection refused" >&2; exit 255; fi
if [ -n "${FAKE_SSH_NEED_SIGNIN:-}" ] && [ ! -e "$FAKE_SSH_NEED_SIGNIN" ]; then
  if [ "$batch" = 1 ]; then echo "$host: Permission denied (publickey,password)." >&2; exit 255; fi
  printf "%s's password: " "$host"
  IFS= read -r pw
  [ "$pw" = secret ] || { echo "Permission denied, please try again." >&2; exit 255; }
  : > "$FAKE_SSH_NEED_SIGNIN"
fi
if [ -n "$fwd" ]; then exec "$FAKE_NETCAT" connect "$fwd"; fi
if [ -n "$rfwd" ]; then
  case "$rfwd" in 127.0.0.1:0:*) exec "$FAKE_NETCAT" rforward "${rfwd#127.0.0.1:0:}";; *) echo "fake ssh: unexpected -R $rfwd" >&2; exit 255;; esac
fi
cd "$FAKE_REMOTE_HOME" || exit 255
if [ -n "${FAKE_REMOTE_PATH:-}" ]; then PATH="$FAKE_REMOTE_PATH:$PATH"; export PATH; fi
HOME="$FAKE_REMOTE_HOME"
export HOME
case "$*" in
  \'*) exec sh -c "exec $*";;
  *) exec sh -c "$*";;
esac
"#;

const FAKE_DOCKER: &str = r#"#!/bin/sh
log="${FAKE_REMOTE_LOG:-/dev/null}"
{ printf 'docker'; for a in "$@"; do printf ' [%s]' "$(printf '%s' "$a" | tr '\n' ' ')"; done; printf '\n'; } >> "$log"
case "$1" in
  ps) printf '0123456789abcdef\tdevbox\tfake/image:1\tUp 3 minutes\n'; exit 0;;
  exec) shift;;
  *) echo "fake docker: unsupported command $1" >&2; exit 1;;
esac
while [ $# -gt 0 ]; do
  case "$1" in
    -i) shift;;
    -u) shift 2;;
    --) shift; break;;
    -*) echo "fake docker: unexpected option $1" >&2; exit 1;;
    *) echo "fake docker: container before --: $1" >&2; exit 1;;
  esac
done
name="$1"
shift
[ "$name" = devbox ] || { echo "Error response from daemon: No such container: $name" >&2; exit 1; }
cd "$FAKE_REMOTE_HOME" || exit 1
HOME="$FAKE_REMOTE_HOME"
export HOME
exec "$@"
"#;

/// Which launcher a run goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Launcher {
    Ssh,
    Container,
}

impl Launcher {
    /// `--remote` argument.
    pub fn authority(self) -> String {
        match self {
            Launcher::Ssh => format!("ssh-remote+{HOST}"),
            Launcher::Container => format!("attached-container+{}", hex(CONTAINER)),
        }
    }

    /// Trust / recent-folder key prefix (the app's `RemoteHost::key_prefix`).
    pub fn key_prefix(self) -> String {
        self.authority()
    }

    pub fn label(self) -> String {
        match self {
            Launcher::Ssh => format!("SSH: {HOST}"),
            Launcher::Container => format!("Container: {CONTAINER}"),
        }
    }
}

pub fn hex(s: &str) -> String {
    s.bytes().map(|b| format!("{b:02x}")).collect()
}

/// Write the fakes into `dir` (created) and return it (to go first on `PATH`).
pub fn install(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    for (name, text) in [("ssh", FAKE_SSH), ("docker", FAKE_DOCKER)] {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    dir.to_path_buf()
}

/// The logged invocations (one line each: `ssh [arg] [arg]...`).
pub fn log_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log).unwrap_or_default().lines().map(str::to_string).collect()
}
