//! Who is on the other end of an accepted loopback connection.
//!
//! The local Vault endpoint and `ferrum-server`'s relay take a token in the request's path,
//! and while a `curl` runs that path is in its command line, which on Linux every user can
//! read in `/proc/<pid>/cmdline`. So before a token is looked at (and before a connection
//! takes one of the listener's slots), the listener asks whose socket the peer is:
//! [`owner_of`] finds the client socket's row (its local address is the peer, its remote
//! address is the listener) and compares the row's `uid` column with this process's
//! effective uid. The row is looked for in `/proc/net/tcp`, and when that table has none, in
//! `/proc/net/tcp6` as the IPv4-mapped address `::ffff:<peer>` → `::ffff:<listener>`: a
//! dual-stack client (an `AF_INET6` socket connecting to `127.0.0.1`, the default of the JVM
//! and of .NET's dual-mode sockets) has its row only there.
//!
//! * [`Owner::Me`]: the row exists and its uid is ours.
//! * [`Owner::Other`]: the row has another uid or a uid that does not parse, **or there is
//!   no such row in either table** (the peer closed already, or a row we cannot see): never
//!   "allowed". A missing `/proc/net/tcp6` (IPv6 turned off) counts as a table without the
//!   row.
//! * [`Owner::Unknown`]: a table could not be opened or read, or is over [`MAX_TABLE`]
//!   bytes, or the addresses are not IPv4; and on every platform but Linux (Windows: a
//!   standard user cannot read another user's command lines, unverified; macOS: no check, a
//!   stated limit). What the caller does with it is the caller's policy (the endpoint
//!   refuses it on Linux).
//!
//! Each table is read streaming, through one reused line buffer, at most [`MAX_TABLE`] bytes
//! **each** (so at most twice that in all), and the read stops at the first row that
//! matches. The cost is bounded by size only, no timer. [`parse`] and [`parse_both`] are the
//! same scans over strings, pure, for the fixture tests. A pure IPv6 row (`::1`) never
//! matches: the listeners bind IPv4 only.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing, clippy::panic, clippy::arithmetic_side_effects))]

use std::io::{self, BufRead, BufReader, Read};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};

/// The most of each table that is read (a busy machine's table can be large).
pub const MAX_TABLE: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Me,
    Other,
    Unknown,
}

/// The owner of the client socket `peer` connected to `listener` (both as `accept` and
/// `local_addr` give them). Linux only; elsewhere [`Owner::Unknown`].
pub fn owner_of(peer: SocketAddr, listener: SocketAddr) -> Owner {
    imp::owner_of(peer, listener)
}

/// [`scan`] over a whole `/proc/net/tcp` text (no `tcp6` step).
pub fn parse(table: &str, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    scan(table.as_bytes(), peer, listener, my_uid)
}

/// [`scan_both`] over the texts of `/proc/net/tcp` and `/proc/net/tcp6` (`None`: the file
/// does not exist).
pub fn parse_both(tcp: &str, tcp6: Option<&str>, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    scan_both(tcp.as_bytes(), || tcp6.map(str::as_bytes).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound)), peer, listener, my_uid)
}

/// The IPv4 table only: at most [`MAX_TABLE`] bytes of `r`, one line at a time, stopping at
/// the first row whose local address is `peer` and whose remote address is `listener`. No
/// row: [`Owner::Other`]; a read error: [`Owner::Unknown`].
pub fn scan(tcp: impl Read, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    scan_both(tcp, || Err::<&[u8], _>(io::Error::from(io::ErrorKind::NotFound)), peer, listener, my_uid)
}

/// [`owner_of`]'s scan: `tcp` first; only when it has no row, the table `open_tcp6` gives
/// (a `NotFound` error: no such table, so no row; any other error: [`Owner::Unknown`]) for
/// the IPv4-mapped row.
pub fn scan_both<R: Read>(tcp: impl Read, open_tcp6: impl FnOnce() -> io::Result<R>, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    let (SocketAddr::V4(peer), SocketAddr::V4(listener)) = (peer, listener) else {
        return Owner::Unknown;
    };
    let judge = |uid: Option<u32>| if uid == Some(my_uid) { Owner::Me } else { Owner::Other };
    match find(tcp, peer, listener, Family::V4) {
        Found::Row(r) => return judge(r.uid),
        Found::Unknown => return Owner::Unknown,
        Found::NoRow => {}
    }
    let tcp6 = match open_tcp6() {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Owner::Other,
        Err(_) => return Owner::Unknown,
    };
    match find(tcp6, peer, listener, Family::Mapped) {
        Found::Row(r) => judge(r.uid),
        Found::NoRow => Owner::Other,
        Found::Unknown => Owner::Unknown,
    }
}

#[derive(Clone, Copy)]
enum Family {
    /// `/proc/net/tcp`: `HHHHHHHH:PPPP`.
    V4,
    /// `/proc/net/tcp6`: 32 hex digits, an IPv4-mapped address only.
    Mapped,
}

enum Found {
    Row(Row),
    NoRow,
    Unknown,
}

/// The two columns of a connection's row that are used; `None` where one is not a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub(crate) uid: Option<u32>,
    /// The socket's inode, as `/proc/<pid>/fd` names it (`socket:[<inode>]`).
    pub(crate) inode: Option<u64>,
}

/// The row of the connection `peer` → `listener` in `/proc/net/tcp`, or in `/proc/net/tcp6` as
/// its IPv4-mapped address. None: no such row, or a table that could not be read.
#[cfg(target_os = "linux")]
pub(crate) fn row_of(peer: SocketAddr, listener: SocketAddr) -> Option<Row> {
    let (SocketAddr::V4(peer), SocketAddr::V4(listener)) = (peer, listener) else { return None };
    let look = |path: &str, family| match std::fs::File::open(path).map(|f| find(f, peer, listener, family)) {
        Ok(Found::Row(r)) => Some(r),
        _ => None,
    };
    look("/proc/net/tcp", Family::V4).or_else(|| look("/proc/net/tcp6", Family::Mapped))
}

fn find(r: impl Read, peer: SocketAddrV4, listener: SocketAddrV4, family: Family) -> Found {
    // One byte over the bound tells "exactly the bound" from "more".
    let limit = u64::try_from(MAX_TABLE).unwrap_or(u64::MAX).saturating_add(1);
    let mut r = BufReader::with_capacity(8 * 1024, r.take(limit));
    let mut line: Vec<u8> = Vec::with_capacity(256);
    let mut total = 0usize;
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) => return Found::NoRow,
            Ok(n) => total = total.saturating_add(n),
            Err(_) => return Found::Unknown,
        }
        if total > MAX_TABLE {
            return Found::Unknown;
        }
        if let Some(row) = row_of_line(&line, peer, listener, family) {
            // A matching row whose uid column does not parse is not ours (fail closed).
            return Found::Row(row);
        }
    }
}

/// The row when `line` is that of the connection `peer` → `listener`; `None` for any other line (the header,
/// another connection, a row of the other family, a line of another shape).
fn row_of_line(line: &[u8], peer: SocketAddrV4, listener: SocketAddrV4, family: Family) -> Option<Row> {
    let line = std::str::from_utf8(line).ok()?;
    // sl local_address rem_address st tx_queue:rx_queue tr:tm->when retrnsmt uid timeout inode ...
    let mut f = line.split_ascii_whitespace();
    let sl = f.next()?;
    if !sl.ends_with(':') {
        return None;
    }
    let parse = match family {
        Family::V4 => addr as fn(&str) -> Option<SocketAddrV4>,
        Family::Mapped => mapped_addr,
    };
    let local = parse(f.next()?)?;
    let remote = parse(f.next()?)?;
    if local != peer || remote != listener {
        return None;
    }
    let uid = f.nth(4).and_then(|u| u.parse::<u32>().ok());
    let inode = f.nth(1).and_then(|i| i.parse::<u64>().ok());
    Some(Row { uid, inode })
}

fn hex_ok(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `HHHHHHHH:PPPP`: the IPv4 address as the kernel prints it (`%08X` of the address's four
/// bytes read as a native-endian `u32`) and the port (`%04X`).
fn addr(s: &str) -> Option<SocketAddrV4> {
    let (ip, port) = s.split_once(':')?;
    if ip.len() != 8 || port.len() != 4 || !hex_ok(ip) || !hex_ok(port) {
        return None;
    }
    let ip = u32::from_str_radix(ip, 16).ok()?;
    let port = u16::from_str_radix(port, 16).ok()?;
    Some(SocketAddrV4::new(Ipv4Addr::from(ip.to_ne_bytes()), port))
}

/// 32 hex digits and `:PPPP`: the IPv6 address as the kernel prints it (four `%08X` of its
/// four 32-bit words read as native-endian `u32`s), kept only when it is IPv4-mapped
/// (`::ffff:a.b.c.d`), as that IPv4 address.
fn mapped_addr(s: &str) -> Option<SocketAddrV4> {
    let (ip, port) = s.split_once(':')?;
    if ip.len() != 32 || port.len() != 4 || !hex_ok(ip) || !hex_ok(port) {
        return None;
    }
    let mut bytes = [0u8; 16];
    let (words, _) = bytes.as_chunks_mut::<4>();
    for (word, out) in words.iter_mut().enumerate() {
        let start = word.checked_mul(8)?;
        let hex = ip.get(start..start.checked_add(8)?)?;
        *out = u32::from_str_radix(hex, 16).ok()?.to_ne_bytes();
    }
    let v4 = Ipv6Addr::from(bytes).to_ipv4_mapped()?;
    let port = u16::from_str_radix(port, 16).ok()?;
    Some(SocketAddrV4::new(v4, port))
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Owner;
    use std::net::SocketAddr;

    pub fn owner_of(peer: SocketAddr, listener: SocketAddr) -> Owner {
        // SAFETY: `geteuid` takes nothing, cannot fail and touches no memory of ours.
        let me = unsafe { libc::geteuid() };
        match std::fs::File::open("/proc/net/tcp") {
            Ok(f) => super::scan_both(f, || std::fs::File::open("/proc/net/tcp6"), peer, listener, me),
            Err(_) => Owner::Unknown,
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::Owner;
    use std::net::SocketAddr;

    pub fn owner_of(_peer: SocketAddr, _listener: SocketAddr) -> Owner {
        Owner::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    const ME: u32 = 1000;
    const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

    fn sa(ip: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::from((ip, port))
    }

    /// An address as the kernel prints it on this machine.
    fn hex(a: SocketAddr) -> String {
        let SocketAddr::V4(a) = a else { panic!("IPv4 only") };
        format!("{:08X}:{:04X}", u32::from_ne_bytes(a.ip().octets()), a.port())
    }

    fn row(n: usize, local: SocketAddr, remote: SocketAddr, uid: &str) -> String {
        format!("{n:4}: {} {} 01 00000000:00000000 00:00000000 00000000 {uid:>5}        0 {} 1 0000000000000000 20 4 30 10 -1\n", hex(local), hex(remote), 40000 + n)
    }

    /// An IPv4 address as `/proc/net/tcp6` prints its IPv4-mapped form on this machine.
    fn hex6(a: SocketAddr) -> String {
        let SocketAddr::V4(a) = a else { panic!("IPv4 only") };
        let o = a.ip().to_ipv6_mapped().octets();
        let words: String = o.as_chunks::<4>().0.iter().map(|w| format!("{:08X}", u32::from_ne_bytes(*w))).collect();
        format!("{words}:{:04X}", a.port())
    }

    fn row6(n: usize, local: &str, remote: &str, uid: &str) -> String {
        format!("{n:4}: {local} {remote} 01 00000000:00000000 00:00000000 00000000 {uid:>5}        0 {} 1 0000000000000000 20 4 30 10 -1\n", 50000 + n)
    }

    fn listener() -> SocketAddr {
        sa([127, 0, 0, 1], 41234)
    }

    fn peer() -> SocketAddr {
        sa([127, 0, 0, 1], 52000)
    }

    #[test]
    fn the_same_uid_is_me_another_uid_and_a_missing_row_are_other() {
        // The listening socket and the accepted one (local = listener) are ours in every
        // table; only the client's row (local = peer) decides.
        let base = format!("{HEADER}{}{}", row(0, listener(), sa([0, 0, 0, 0], 0), "1000"), row(1, listener(), peer(), "1000"));
        let mine = format!("{base}{}", row(2, peer(), listener(), "1000"));
        assert_eq!(parse(&mine, peer(), listener(), ME), Owner::Me);
        let theirs = format!("{base}{}", row(2, peer(), listener(), "1001"));
        assert_eq!(parse(&theirs, peer(), listener(), ME), Owner::Other);
        let root = format!("{base}{}", row(2, peer(), listener(), "0"));
        assert_eq!(parse(&root, peer(), listener(), ME), Owner::Other);
        // No row for the peer (it closed already, or is not visible): never allowed.
        assert_eq!(parse(&base, peer(), listener(), ME), Owner::Other);
        assert_eq!(parse(HEADER, peer(), listener(), ME), Owner::Other);
        assert_eq!(parse("", peer(), listener(), ME), Owner::Other);
        // The row matches but its uid column is not a number: not ours.
        let garbled = format!("{base}{}", row(2, peer(), listener(), "x1000"));
        assert_eq!(parse(&garbled, peer(), listener(), ME), Owner::Other);
        let short = format!("{base}   2: {} {} 01 00000000:00000000\n", hex(peer()), hex(listener()));
        assert_eq!(parse(&short, peer(), listener(), ME), Owner::Other);
        // The first matching row decides; the scan stops there.
        let first = format!("{base}{}{}", row(2, peer(), listener(), "1001"), row(3, peer(), listener(), "1000"));
        assert_eq!(parse(&first, peer(), listener(), ME), Owner::Other);
        // A last line without its line end is read.
        let unended = mine.trim_end_matches('\n');
        assert_eq!(parse(unended, peer(), listener(), ME), Owner::Me);
    }

    struct Failing;

    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        }
    }

    /// Lines of other connections, endlessly.
    struct Endless(Vec<u8>, usize);

    impl Read for Endless {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut n = 0;
            while n < buf.len() {
                let Some(b) = self.0.get(self.1 % self.0.len()) else { break };
                if let Some(slot) = buf.get_mut(n) {
                    *slot = *b;
                }
                n += 1;
                self.1 += 1;
            }
            Ok(n)
        }
    }

    #[test]
    fn an_unreadable_or_oversized_table_is_unknown() {
        assert_eq!(scan(Failing, peer(), listener(), ME), Owner::Unknown);
        let other = row(0, sa([127, 0, 0, 1], 1), sa([127, 0, 0, 1], 2), "1000");
        assert_eq!(scan(Endless(other.clone().into_bytes(), 0), peer(), listener(), ME), Owner::Unknown);
        // A table over the bound as a string, the matching row past it.
        let mut big = String::from(HEADER);
        while big.len() <= MAX_TABLE {
            big.push_str(&other);
        }
        big.push_str(&row(9, peer(), listener(), "1000"));
        assert_eq!(parse(&big, peer(), listener(), ME), Owner::Unknown);
        // The same row before the bound is found.
        let early = format!("{HEADER}{}{big}", row(9, peer(), listener(), "1000"));
        assert_eq!(parse(&early, peer(), listener(), ME), Owner::Me);
        // Addresses that are not IPv4 cannot be looked up here.
        let v6: SocketAddr = "[::1]:52000".parse().unwrap_or_else(|_| panic!("address"));
        assert_eq!(parse(&format!("{HEADER}{}", row(2, peer(), listener(), "1000")), v6, listener(), ME), Owner::Unknown);
    }

    #[test]
    fn rows_of_other_ports_and_ipv6_rows_do_not_match() {
        let others = [
            // Another client port.
            row(2, sa([127, 0, 0, 1], 52001), listener(), "1000"),
            // The right client port to another listener port.
            row(3, peer(), sa([127, 0, 0, 1], 41235), "1000"),
            // The right ports on another loopback address.
            row(4, sa([127, 0, 0, 2], 52000), listener(), "1000"),
            // The accepted socket: local and remote the other way round (ours).
            row(5, listener(), peer(), "1000"),
        ];
        let ipv6 = format!(
            "   6: 0000000000000000FFFF00000100007F:{:04X} 0000000000000000FFFF00000100007F:{:04X} 01 00000000:00000000 00:00000000 00000000  1000        0 7 1\n",
            peer().port(),
            listener().port()
        );
        let mut t = String::from(HEADER);
        for o in &others {
            t.push_str(o);
        }
        t.push_str(&ipv6);
        assert_eq!(parse(&t, peer(), listener(), ME), Owner::Other);
        // With the peer's own row (another user's) after them, that row decides.
        t.push_str(&row(7, peer(), listener(), "1001"));
        assert_eq!(parse(&t, peer(), listener(), ME), Owner::Other);
        t.push_str(&row(8, peer(), listener(), "1000"));
        assert_eq!(parse(&t, peer(), listener(), ME), Owner::Other);
        // Hex in lower case and the kernel's upper case are the same address.
        let lower = row(9, peer(), listener(), "1000").to_ascii_lowercase();
        assert_eq!(parse(&format!("{HEADER}{lower}"), peer(), listener(), ME), Owner::Me);
    }

    #[test]
    fn a_dual_stack_client_s_row_is_found_in_tcp6() {
        let v4 = format!("{HEADER}{}", row(0, listener(), sa([0, 0, 0, 0], 0), "1000"));
        let mine = format!("{HEADER}{}", row6(0, &hex6(peer()), &hex6(listener()), "1000"));
        let theirs = format!("{HEADER}{}", row6(0, &hex6(peer()), &hex6(listener()), "1001"));
        assert_eq!(parse_both(&v4, Some(&mine), peer(), listener(), ME), Owner::Me);
        assert_eq!(parse_both(&v4, Some(&theirs), peer(), listener(), ME), Owner::Other);
        assert_eq!(parse_both(&v4, Some(HEADER), peer(), listener(), ME), Owner::Other);
        // IPv6 turned off: no tcp6 at all, so no row anywhere.
        assert_eq!(parse_both(&v4, None, peer(), listener(), ME), Owner::Other);
        // The v4-only scan never looks at tcp6.
        assert_eq!(parse(&v4, peer(), listener(), ME), Owner::Other);
        // A tcp6 that cannot be opened or read, or is over the bound: unknown.
        let denied = || Err::<&[u8], _>(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(scan_both(v4.as_bytes(), denied, peer(), listener(), ME), Owner::Unknown);
        assert_eq!(scan_both(v4.as_bytes(), || Ok(Failing), peer(), listener(), ME), Owner::Unknown);
        let other6 = row6(1, &hex6(sa([127, 0, 0, 1], 1)), &hex6(sa([127, 0, 0, 1], 2)), "1000");
        assert_eq!(scan_both(v4.as_bytes(), || Ok(Endless(other6.clone().into_bytes(), 0)), peer(), listener(), ME), Owner::Unknown);
        // The row in tcp decides; tcp6 is not opened.
        let opened = std::cell::Cell::new(false);
        let v4_mine = format!("{v4}{}", row(1, peer(), listener(), "1001"));
        let open = || {
            opened.set(true);
            Ok(mine.as_bytes())
        };
        assert_eq!(scan_both(v4_mine.as_bytes(), open, peer(), listener(), ME), Owner::Other);
        assert!(!opened.get());
        // Pure IPv6 rows with the same ports (`::1`, `::`, `::127.0.0.1` IPv4-compatible) never match.
        let loop6 = format!("{}:{:04X}", "00000000000000000000000001000000", peer().port());
        let loop6l = format!("{}:{:04X}", "00000000000000000000000001000000", listener().port());
        let compat = |a: SocketAddr| hex6(a).replacen("0000FFFF", "00000000", 1).replacen("FFFF0000", "00000000", 1);
        let pure = format!("{HEADER}{}{}", row6(2, &loop6, &loop6l, "1000"), row6(3, &compat(peer()), &compat(listener()), "1000"));
        assert_eq!(parse_both(&v4, Some(&pure), peer(), listener(), ME), Owner::Other);
        // The reversed mapped row (the accepted socket of an IPv6 listener) is not the peer's.
        let reversed = format!("{HEADER}{}", row6(4, &hex6(listener()), &hex6(peer()), "1000"));
        assert_eq!(parse_both(&v4, Some(&reversed), peer(), listener(), ME), Owner::Other);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_dual_stack_connection_is_mine() {
        if !std::path::Path::new("/proc/net/tcp6").exists() {
            // IPv6 is off in this kernel: no dual-stack socket can exist.
            return;
        }
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let at = l.local_addr().unwrap_or_else(|e| panic!("addr: {e}"));
        // An AF_INET6 socket (IPV6_V6ONLY off, Linux's default) to `::ffff:127.0.0.1`.
        let mapped = SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), at.port()));
        let c = std::net::TcpStream::connect(mapped).unwrap_or_else(|e| panic!("dual-stack connect: {e}"));
        let mine = c.local_addr().unwrap_or_else(|e| panic!("addr: {e}"));
        assert!(mine.is_ipv6(), "{mine}");
        let (_s, peer) = l.accept().unwrap_or_else(|e| panic!("accept: {e}"));
        assert_eq!(peer, SocketAddr::from((Ipv4Addr::LOCALHOST, mine.port())));
        // The kernel's own text has the row exactly as the fixtures write it, and only there.
        let tcp6 = std::fs::read_to_string("/proc/net/tcp6").unwrap_or_else(|e| panic!("tcp6: {e}"));
        assert!(tcp6.contains(&format!("{} {}", hex6(peer), hex6(at))), "the mapped row's form differs from the fixtures'");
        let tcp = std::fs::read_to_string("/proc/net/tcp").unwrap_or_else(|e| panic!("tcp: {e}"));
        assert!(!tcp.contains(&format!("{} {}", hex(peer), hex(at))));
        assert_eq!(owner_of(peer, at), Owner::Me);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_real_loopback_connection_is_mine() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let at = l.local_addr().unwrap_or_else(|e| panic!("addr: {e}"));
        let c = std::net::TcpStream::connect(at).unwrap_or_else(|e| panic!("connect: {e}"));
        let (_s, peer) = l.accept().unwrap_or_else(|e| panic!("accept: {e}"));
        assert_eq!(peer, c.local_addr().unwrap_or_else(|e| panic!("addr: {e}")));
        assert_eq!(owner_of(peer, at), Owner::Me);
        // A port nobody uses: no row.
        assert_eq!(owner_of(SocketAddr::from(([127, 0, 0, 1], 1)), at), Owner::Other);
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn elsewhere_the_owner_is_unknown() {
        assert_eq!(owner_of(peer(), listener()), Owner::Unknown);
    }
}
