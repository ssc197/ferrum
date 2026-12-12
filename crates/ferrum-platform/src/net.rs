//! Network interface addresses and their classification (collaboration invites).
//!
//! [`local_addresses`] lists the addresses of the interfaces that are up (`getifaddrs` on
//! Unix, `GetAdaptersAddresses` on Windows). [`classify`] and [`invite_addresses`] are pure
//! and tested everywhere: an invite lists Tailscale addresses first, then private IPv4,
//! then other global IPv4, then unique-local and global IPv6; loopback, link-local,
//! multicast, unspecified, documentation and reserved addresses are never listed.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What kind of address an interface address is, for the invite order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AddrClass {
    Unspecified,
    Loopback,
    LinkLocal,
    Multicast,
    /// Documentation, benchmarking, broadcast, `0.0.0.0/8`, `240.0.0.0/4`: never a host.
    Reserved,
    /// `100.64.0.0/10` (Tailscale's range; carrier-grade NAT shares it) and
    /// `fd7a:115c:a1e0::/48`.
    Tailscale,
    /// `10/8`, `172.16/12`, `192.168/16`.
    PrivateV4,
    GlobalV4,
    /// `fc00::/7` (outside Tailscale's prefix).
    UniqueLocalV6,
    GlobalV6,
}

/// One address of an interface that is up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalAddr {
    pub ip: IpAddr,
    /// The interface name (`eth0`, `tailscale0`; on Windows the adapter's friendly name).
    pub interface: String,
}

/// Most addresses an invite link carries.
pub const MAX_INVITE_ADDRESSES: usize = 8;

pub fn classify(ip: IpAddr) -> AddrClass {
    match ip {
        IpAddr::V4(v4) => classify_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => classify_v4(v4),
            None => classify_v6(v6),
        },
    }
}

fn classify_v4(ip: Ipv4Addr) -> AddrClass {
    let o = ip.octets();
    if ip.is_unspecified() {
        AddrClass::Unspecified
    } else if ip.is_loopback() {
        AddrClass::Loopback
    } else if ip.is_link_local() {
        AddrClass::LinkLocal
    } else if ip.is_multicast() {
        AddrClass::Multicast
    } else if o[0] == 0
        || o[0] >= 240
        || ip.is_documentation()
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)
    {
        AddrClass::Reserved
    } else if o[0] == 100 && (o[1] & 0xc0) == 64 {
        AddrClass::Tailscale
    } else if ip.is_private() {
        AddrClass::PrivateV4
    } else {
        AddrClass::GlobalV4
    }
}

fn classify_v6(ip: Ipv6Addr) -> AddrClass {
    let s = ip.segments();
    if ip.is_unspecified() {
        AddrClass::Unspecified
    } else if ip.is_loopback() {
        AddrClass::Loopback
    } else if (s[0] & 0xffc0) == 0xfe80 {
        AddrClass::LinkLocal
    } else if ip.is_multicast() {
        AddrClass::Multicast
    } else if s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0 {
        AddrClass::Tailscale
    } else if (s[0] & 0xfe00) == 0xfc00 {
        AddrClass::UniqueLocalV6
    } else if s[0] == 0x2001 && s[1] == 0x0db8 {
        AddrClass::Reserved
    } else if (s[0] & 0xe000) == 0x2000 {
        AddrClass::GlobalV6
    } else {
        // IPv4-compatible, discard-only, 6to4 relays and the rest of the unassigned space.
        AddrClass::Reserved
    }
}

/// Rank in an invite (lower first), or `None` for an address an invite never lists.
pub fn invite_rank(ip: IpAddr) -> Option<u8> {
    let v6 = u8::from(ip.is_ipv6());
    match classify(ip) {
        AddrClass::Tailscale => Some(v6),
        AddrClass::PrivateV4 => Some(2),
        AddrClass::GlobalV4 => Some(3),
        AddrClass::UniqueLocalV6 | AddrClass::GlobalV6 => Some(4),
        AddrClass::Unspecified | AddrClass::Loopback | AddrClass::LinkLocal | AddrClass::Multicast | AddrClass::Reserved => None,
    }
}

/// The addresses an invite lists, most preferred first: listable ones only, without
/// duplicates, stable within a rank, at most [`MAX_INVITE_ADDRESSES`].
pub fn invite_addresses(addrs: &[IpAddr]) -> Vec<IpAddr> {
    let mut v: Vec<(u8, IpAddr)> = Vec::new();
    for &ip in addrs {
        let ip = match ip {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
            _ => ip,
        };
        if let Some(r) = invite_rank(ip)
            && !v.iter().any(|(_, x)| *x == ip)
        {
            v.push((r, ip));
        }
    }
    v.sort_by_key(|(r, _)| *r);
    v.into_iter().map(|(_, ip)| ip).take(MAX_INVITE_ADDRESSES).collect()
}

/// The addresses of every interface that is up (loopback included: callers filter with
/// [`invite_addresses`]).
pub fn local_addresses() -> std::io::Result<Vec<LocalAddr>> {
    imp::local_addresses()
}

#[cfg(unix)]
mod imp {
    use super::LocalAddr;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    pub fn local_addresses() -> std::io::Result<Vec<LocalAddr>> {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `getifaddrs` fills `head` with a list we free below with `freeifaddrs`.
        if unsafe { libc::getifaddrs(&mut head) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut out = Vec::new();
        let mut p = head;
        while !p.is_null() {
            // SAFETY: `p` is a node of the list `getifaddrs` returned, alive until freed.
            let ifa = unsafe { &*p };
            p = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || (ifa.ifa_flags & libc::IFF_UP as libc::c_uint) == 0 {
                continue;
            }
            // SAFETY: `ifa_addr` is non-null and points to a sockaddr whose family tells its
            // real type; the name is a NUL-terminated string owned by the list.
            let (family, name) = unsafe {
                (i32::from((*ifa.ifa_addr).sa_family), std::ffi::CStr::from_ptr(ifa.ifa_name).to_string_lossy().into_owned())
            };
            let ip = match family {
                libc::AF_INET => {
                    // SAFETY: family AF_INET: the address is a `sockaddr_in`.
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)))
                }
                libc::AF_INET6 => {
                    // SAFETY: family AF_INET6: the address is a `sockaddr_in6`.
                    let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                    IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr))
                }
                _ => continue,
            };
            out.push(LocalAddr { ip, interface: name });
        }
        // SAFETY: `head` came from a successful `getifaddrs`.
        unsafe { libc::freeifaddrs(head) };
        Ok(out)
    }
}

#[cfg(windows)]
mod imp {
    use super::LocalAddr;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_SUCCESS};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
    };
    use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

    pub fn local_addresses() -> std::io::Result<Vec<LocalAddr>> {
        let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER;
        let mut len: u32 = 16 * 1024;
        let mut buf: Vec<u64>;
        let mut tries = 0;
        loop {
            // u64 elements: the adapter records need 8-byte alignment.
            buf = vec![0u64; (len as usize).div_ceil(8)];
            // SAFETY: `buf` holds `len` writable, suitably aligned bytes.
            let r = unsafe {
                GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH, &mut len)
            };
            if r == ERROR_SUCCESS {
                break;
            }
            tries += 1;
            if r != ERROR_BUFFER_OVERFLOW || tries > 4 {
                return Err(std::io::Error::from_raw_os_error(r as i32));
            }
        }
        let mut out = Vec::new();
        let mut a = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !a.is_null() {
            // SAFETY: `a` walks the adapter list GetAdaptersAddresses wrote into `buf`.
            let ad = unsafe { &*a };
            a = ad.Next;
            if ad.OperStatus != IfOperStatusUp {
                continue;
            }
            let name = if ad.FriendlyName.is_null() {
                String::new()
            } else {
                // SAFETY: a NUL-terminated wide string inside `buf`.
                unsafe {
                    let mut n = 0;
                    while *ad.FriendlyName.add(n) != 0 {
                        n += 1;
                    }
                    String::from_utf16_lossy(std::slice::from_raw_parts(ad.FriendlyName, n))
                }
            };
            let mut u = ad.FirstUnicastAddress;
            while !u.is_null() {
                // SAFETY: `u` walks the adapter's unicast list inside `buf`.
                let ua = unsafe { &*u };
                u = ua.Next;
                let sa = ua.Address.lpSockaddr;
                if sa.is_null() {
                    continue;
                }
                // SAFETY: `sa` points to a sockaddr whose family tells its real type.
                let ip = unsafe {
                    match (*sa).sa_family {
                        AF_INET => {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.S_un.S_addr)))
                        }
                        AF_INET6 => {
                            let sin6 = &*(sa as *const SOCKADDR_IN6);
                            IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.u.Byte))
                        }
                        _ => continue,
                    }
                };
                out.push(LocalAddr { ip, interface: name.clone() });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn classification_table() {
        use AddrClass::*;
        let table: &[(&str, AddrClass)] = &[
            ("0.0.0.0", Unspecified),
            ("::", Unspecified),
            ("127.0.0.1", Loopback),
            ("127.3.4.5", Loopback),
            ("::1", Loopback),
            ("::ffff:127.0.0.1", Loopback),
            ("169.254.10.1", LinkLocal),
            ("fe80::1", LinkLocal),
            ("febf::1", LinkLocal),
            ("224.0.0.1", Multicast),
            ("ff02::1", Multicast),
            ("255.255.255.255", Reserved),
            ("240.0.0.1", Reserved),
            ("0.1.2.3", Reserved),
            ("192.0.2.7", Reserved),
            ("198.51.100.7", Reserved),
            ("203.0.113.7", Reserved),
            ("198.18.0.1", Reserved),
            ("198.19.255.1", Reserved),
            ("192.0.0.8", Reserved),
            ("2001:db8::1", Reserved),
            ("::2", Reserved),
            ("100.64.0.1", Tailscale),
            ("100.101.102.103", Tailscale),
            ("100.127.255.254", Tailscale),
            ("100.63.255.255", GlobalV4),
            ("100.128.0.1", GlobalV4),
            ("fd7a:115c:a1e0::1", Tailscale),
            ("fd7a:115c:a1e0:ab12::1", Tailscale),
            ("fd7a:115c:a1e1::1", UniqueLocalV6),
            ("10.0.0.1", PrivateV4),
            ("172.16.0.1", PrivateV4),
            ("172.31.255.1", PrivateV4),
            ("172.32.0.1", GlobalV4),
            ("192.168.1.20", PrivateV4),
            ("::ffff:192.168.1.20", PrivateV4),
            ("8.8.8.8", GlobalV4),
            ("fc00::1", UniqueLocalV6),
            ("fd12:3456::1", UniqueLocalV6),
            ("2a01:4f8::1", GlobalV6),
            ("3fff::1", GlobalV6),
            ("4000::1", Reserved),
        ];
        for (s, want) in table {
            assert_eq!(classify(ip(s)), *want, "{s}");
        }
    }

    #[test]
    fn invite_order_and_filter() {
        let input: Vec<IpAddr> = [
            "127.0.0.1",
            "fe80::1",
            "2a01:4f8::1",
            "192.168.1.20",
            "fd12::1",
            "fd7a:115c:a1e0::5",
            "8.8.8.8",
            "100.101.102.103",
            "169.254.1.1",
            "10.0.0.2",
            "192.168.1.20",
            "::ffff:10.0.0.2",
            "::1",
        ]
        .iter()
        .map(|s| ip(s))
        .collect();
        let got = invite_addresses(&input);
        let want: Vec<IpAddr> =
            ["100.101.102.103", "fd7a:115c:a1e0::5", "192.168.1.20", "10.0.0.2", "8.8.8.8", "2a01:4f8::1", "fd12::1"].iter().map(|s| ip(s)).collect();
        assert_eq!(got, want);
    }

    #[test]
    fn invite_caps_the_count() {
        let input: Vec<IpAddr> = (1..=20).map(|i| IpAddr::V4(Ipv4Addr::new(10, 0, 0, i))).collect();
        let got = invite_addresses(&input);
        assert_eq!(got.len(), MAX_INVITE_ADDRESSES);
        assert_eq!(got[0], ip("10.0.0.1"));
    }

    #[test]
    fn local_addresses_include_loopback() {
        let addrs = local_addresses().expect("interface addresses");
        assert!(addrs.iter().any(|a| a.ip.is_loopback()), "{addrs:?}");
        assert!(addrs.iter().all(|a| !a.interface.is_empty()), "{addrs:?}");
    }
}
