//! The language servers Ferrum can install: a server is a component whose id is
//! `lsp-<server>-<platform>` and whose one file is the server's program. The names and the
//! platforms are part of the manifest's line rules ([`crate::rules`]); this is what the editor
//! shows for each and how it finds the id for the machine it runs on.

use crate::rules::{LSP_PLATFORMS, LSP_SERVERS};

/// One language server of the catalogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Server {
    /// The command that starts it, which is also its name in a component id.
    pub name: &'static str,
    /// Its name in a sentence: "rust-analyzer".
    pub title: &'static str,
    /// Its name in a list: "rust-analyzer (Rust language server)".
    pub long_title: &'static str,
}

/// The catalogue, in the order of [`LSP_SERVERS`].
pub const SERVERS: [Server; 4] = [
    Server { name: "rust-analyzer", title: "rust-analyzer", long_title: "rust-analyzer (Rust language server)" },
    Server { name: "ty", title: "ty", long_title: "ty (Python language server)" },
    Server { name: "marksman", title: "Marksman", long_title: "Marksman (Markdown language server)" },
    Server { name: "taplo", title: "Taplo", long_title: "Taplo (TOML language server)" },
];

/// The catalogue's row for a command. Only the bare name is one: a path, or the name with an
/// extension, is some other program the user chose.
pub fn server(command: &str) -> Option<&'static Server> {
    SERVERS.iter().find(|s| s.name == command)
}

/// The server and the platform a component id names (`None`: not a language server's id).
pub fn parse_id(id: &str) -> Option<(&'static Server, &'static str)> {
    let (name, platform) = crate::rules::lsp_id(id)?;
    Some((server(name)?, platform))
}

/// The platform name of an operating system and an architecture, spelled as
/// `std::env::consts::OS` and `ARCH` spell them. `None`: no server is built for it.
pub fn platform_of(os: &str, arch: &str) -> Option<&'static str> {
    let want = format!("{os}-{arch}");
    LSP_PLATFORMS.iter().find(|p| **p == want).copied()
}

/// The platform this executable was built for.
pub fn this_platform() -> Option<&'static str> {
    platform_of(std::env::consts::OS, std::env::consts::ARCH)
}

/// The component id of `server` (a catalogue name) for `platform`.
pub fn id_for(server: &str, platform: &str) -> Option<String> {
    (LSP_SERVERS.contains(&server) && LSP_PLATFORMS.contains(&platform)).then(|| format!("lsp-{server}-{platform}"))
}

/// The component id of `server` for the platform this executable was built for.
pub fn id_here(server: &str) -> Option<String> {
    id_for(server, this_platform()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalogue_covers_the_names_of_the_line_rules() {
        let names: Vec<&str> = SERVERS.iter().map(|s| s.name).collect();
        assert_eq!(names, LSP_SERVERS);
        for s in SERVERS {
            assert!(s.long_title.starts_with(s.title) && s.long_title.ends_with("language server)"), "{s:?}");
        }
    }

    #[test]
    fn ids_round_trip_for_every_server_and_platform() {
        for s in SERVERS {
            for p in LSP_PLATFORMS {
                let id = id_for(s.name, p).unwrap();
                assert_eq!(id, format!("lsp-{}-{p}", s.name));
                assert_eq!(parse_id(&id), Some((server(s.name).unwrap(), p)));
                assert!(crate::manifest::is_id(&id));
            }
        }
        assert_eq!(id_for("rust-analyzer", "linux-sparc64"), None);
        assert_eq!(id_for("pyright-langserver", "linux-x86_64"), None);
        assert_eq!(parse_id("grammars-web"), None);
        assert_eq!(parse_id("lsp-rust-analyzer"), None);
    }

    #[test]
    fn platforms_map_from_the_os_and_the_architecture() {
        assert_eq!(platform_of("linux", "x86_64"), Some("linux-x86_64"));
        assert_eq!(platform_of("linux", "aarch64"), Some("linux-aarch64"));
        assert_eq!(platform_of("windows", "x86_64"), Some("windows-x86_64"));
        assert_eq!(platform_of("macos", "aarch64"), Some("macos-aarch64"));
        for (os, arch) in [("macos", "x86_64"), ("windows", "aarch64"), ("freebsd", "x86_64"), ("linux", "riscv64"), ("", "")] {
            assert_eq!(platform_of(os, arch), None, "{os} {arch}");
        }
        // The id of this build's platform, when it has one, names that platform.
        match this_platform() {
            Some(p) => assert_eq!(id_here("taplo"), Some(format!("lsp-taplo-{p}"))),
            None => assert_eq!(id_here("taplo"), None),
        }
    }

    #[test]
    fn only_a_bare_catalogue_name_is_a_server() {
        assert!(server("rust-analyzer").is_some());
        for c in ["", "rust-analyzer.exe", "/usr/bin/rust-analyzer", "./taplo", "Taplo", " taplo", "pyright-langserver"] {
            assert!(server(c).is_none(), "{c:?}");
        }
    }
}
