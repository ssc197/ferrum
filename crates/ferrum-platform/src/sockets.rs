//! Accepted sockets.
//!
//! [`no_inherit`] clears an accepted socket's inherit flag on Windows, so no process Ferrum
//! starts while a request is being answered (a terminal, `git`, another chat's `claude`) holds
//! that connection. `std` creates a listening socket without the flag, but whether `accept`'s
//! socket inherits that is not documented, and Rust's `Command` starts children with handle
//! inheritance on; so the flag is cleared here, in code, for every accepted connection of the
//! Vault endpoint and of `ferrum-server`'s relay. Elsewhere: nothing (`std` sets `CLOEXEC`).

use std::net::TcpStream;

/// Clears `s`'s inherit flag (Windows: `SetHandleInformation(socket, HANDLE_FLAG_INHERIT, 0)`).
/// `false` when Windows refused, so the caller can close the connection (fail closed). Other
/// platforms: `true`, nothing done.
#[cfg(windows)]
pub fn no_inherit(s: &TcpStream) -> bool {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
    // A SOCKET is a kernel handle that SetHandleInformation accepts (Winsock documents it).
    let h = s.as_raw_socket() as usize as HANDLE;
    // SAFETY: `h` is the live socket `s` owns for the length of this call; the call changes
    // only the handle's flags.
    unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) != 0 }
}

/// See the Windows version: nothing to do here (`std` opens sockets with `CLOEXEC`).
#[cfg(not(windows))]
pub fn no_inherit(_s: &TcpStream) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_accepted_socket_s_flag_is_cleared() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        assert!(no_inherit(&s));
        assert!(no_inherit(&c));
    }

    /// Windows: the flag reads 0 afterwards.
    #[cfg(windows)]
    #[test]
    fn the_flag_reads_clear_afterwards() {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _c = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (s, _) = l.accept().unwrap();
        assert!(no_inherit(&s));
        let mut flags = 0u32;
        // SAFETY: a live socket handle and a valid out pointer.
        let ok = unsafe { GetHandleInformation(s.as_raw_socket() as usize as HANDLE, &mut flags) };
        assert!(ok != 0);
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
    }
}
