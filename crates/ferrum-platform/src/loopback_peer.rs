//! Who is on the other end of an accepted loopback connection.
//!
//! The local Vault endpoint and `ferrum-server`'s relay take a token in the request's path,
//! and while a `curl` runs that path is in its command line, which on Linux every user can
//! read in `/proc/<pid>/cmdline`. So before a token is looked at, the listener asks whose
//! socket the peer is: [`owner_of`] finds the client socket's row in `/proc/net/tcp` (its
//! local address is the peer, its remote address is the listener) and compares the row's
//! `uid` column with this process's effective uid.
//!
//! * [`Owner::Me`]: the row exists and its uid is ours.
//!   already, or a row we cannot see): never "allowed".
//!   addresses are not IPv4; and on every platform but Linux (Windows: a standard user
//!   cannot read another user's command lines; macOS: no check, a stated limit). What the
//!   caller does with it is the caller's policy.
//!
//! The table is read on the calling thread (a connection's handler thread, never the UI
//! thread), streaming, through one reused line buffer, and the read stops at the first row
//! that matches. [`parse`] is the same scan over a string, pure, for the fixture tests.
//! Rows of `/proc/net/tcp6` are never read (the listeners bind IPv4 only); an IPv6 row fed
//! to [`parse`] does not match.

use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

/// The most of `/proc/net/tcp` that is read (a busy machine's table can be large).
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

/// [`owner_of`]'s scan over a whole table (the text of `/proc/net/tcp`). Over
pub fn parse(table: &str, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    scan(table.as_bytes(), peer, listener, my_uid)
}

/// The streaming scan: at most [`MAX_TABLE`] bytes of `r`, one line at a time, stopping at
/// the first row whose local address is `peer` and whose remote address is `listener`.
pub fn scan(r: impl Read, peer: SocketAddr, listener: SocketAddr, my_uid: u32) -> Owner {
    let (SocketAddr::V4(peer), SocketAddr::V4(listener)) = (peer, listener) else {
        return Owner::Unknown;
    };
    // One byte over the bound tells "exactly the bound" from "more".
    let mut r = BufReader::with_capacity(8 * 1024, r.take(MAX_TABLE as u64 + 1));
    let mut line: Vec<u8> = Vec::with_capacity(256);
    let mut total = 0usize;
    loop {
        line.clear();
        match r.read_until(b'\n', &mut line) {
            Ok(0) => return Owner::Other,
            Ok(n) => total += n,
            Err(_) => return Owner::Unknown,
        }
        if total > MAX_TABLE {
            return Owner::Unknown;
        }
        if let Some(uid) = row_uid(&line, peer, listener) {
            // A matching row whose uid column does not parse is not ours (fail closed).
            return if uid == Some(my_uid) { Owner::Me } else { Owner::Other };
        }
    }
}

/// `Some(uid)` when `line` is a row of the connection `peer` → `listener` (`Some(None)`:
/// it matches but its uid column is not a number); `None` for any other line (the header,
/// another connection, an IPv6 row, a line of another shape).
fn row_uid(line: &[u8], peer: SocketAddrV4, listener: SocketAddrV4) -> Option<Option<u32>> {
    let line = std::str::from_utf8(line).ok()?;
    // sl local_address rem_address st tx_queue:rx_queue tr:tm->when retrnsmt uid ...
    let mut f = line.split_ascii_whitespace();
    let sl = f.next()?;
    if !sl.ends_with(':') {
        return None;
    }
    let local = addr(f.next()?)?;
    let remote = addr(f.next()?)?;
    if local != peer || remote != listener {
        return None;
    }
    let uid = f.nth(4).and_then(|u| u.parse::<u32>().ok());
    Some(uid)
}

/// `HHHHHHHH:PPPP`: the IPv4 address as the kernel prints it (`%08X` of the address's four
/// bytes read as a native-endian `u32`) and the port (`%04X`).
fn addr(s: &str) -> Option<SocketAddrV4> {
    let (ip, port) = s.split_once(':')?;
    if ip.len() != 8 || port.len() != 4 || !ip.bytes().chain(port.bytes()).all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let ip = u32::from_str_radix(ip, 16).ok()?;
    let port = u16::from_str_radix(port, 16).ok()?;
    Some(SocketAddrV4::new(Ipv4Addr::from(ip.to_ne_bytes()), port))
}

#[cfg(target_os = "linux")]
mod imp {
    use super::Owner;
    use std::net::SocketAddr;

    pub fn owner_of(peer: SocketAddr, listener: SocketAddr) -> Owner {
        // SAFETY: `geteuid` takes nothing, cannot fail and touches no memory of ours.
        let me = unsafe { libc::geteuid() };
        match std::fs::File::open("/proc/net/tcp") {
            Ok(f) => super::scan(f, peer, listener, me),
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
