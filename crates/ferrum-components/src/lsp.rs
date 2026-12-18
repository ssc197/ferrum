//! The language servers Ferrum can install: a server is a component whose id is
//! `lsp-<server>-<platform>` and whose one file is the server's program, or, for a server of
//! several files, the archive its tree is unpacked from ([`Server::program_in_tree`]). The names
//! and the platforms are part of the manifest's line rules ([`crate::rules`]); this is what the
//! editor shows for each and how it finds the id for the machine it runs on.
//!
//! gopls is no component: the Go project publishes no program of it. It is built by the user's
//! own Go ([`GOPLS_PACKAGE`] at [`GOPLS_VERSION`]) when the user asks for that.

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
    /// The arguments it is started with as a language server.
    pub args: &'static [&'static str],
}

impl Server {
    /// The program inside the unpacked tree of a several-file server for `platform`, with `/`
    /// between the names (`bin/clangd`, `bin/clangd.exe`). `None`: the server is one file, which
    /// is its program.
    pub fn program_in_tree(&self, platform: &str) -> Option<&'static str> {
        crate::rules::lsp_tree(self.name, platform)
    }
}

/// The Go package of gopls, and the version "Install gopls with Go" builds
/// (`go install <package>@<version>`).
pub const GOPLS_PACKAGE: &str = "golang.org/x/tools/gopls";
pub const GOPLS_VERSION: &str = "v0.25.0";

/// The arguments of `go` that build the pinned gopls into the user's Go bin directory.
pub fn gopls_install_args() -> Vec<String> {
    vec!["install".to_string(), format!("{GOPLS_PACKAGE}@{GOPLS_VERSION}")]
}

/// The catalogue, in the order of [`LSP_SERVERS`].
pub const SERVERS: [Server; 6] = [
    Server { name: "rust-analyzer", title: "rust-analyzer", long_title: "rust-analyzer (Rust language server)", args: &[] },
    Server { name: "ty", title: "ty", long_title: "ty (Python language server)", args: &["server"] },
    Server { name: "marksman", title: "Marksman", long_title: "Marksman (Markdown language server)", args: &["server"] },
    Server { name: "taplo", title: "Taplo", long_title: "Taplo (TOML language server)", args: &["lsp", "stdio"] },
    Server { name: "clangd", title: "clangd", long_title: "clangd (C and C++ language server)", args: &[] },
    Server { name: "tsgo", title: "tsgo", long_title: "tsgo (TypeScript 7 native language server)", args: &["--lsp", "--stdio"] },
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

    /// The servers of several files name their program inside the tree, per platform; the
    /// others have none.
    #[test]
    fn a_server_of_several_files_names_its_program_in_the_tree() {
        let of = |name: &str, platform: &str| server(name).unwrap().program_in_tree(platform);
        assert_eq!(of("clangd", "linux-x86_64"), Some("bin/clangd"));
        assert_eq!(of("clangd", "macos-aarch64"), Some("bin/clangd"));
        assert_eq!(of("clangd", "windows-x86_64"), Some("bin/clangd.exe"));
        assert_eq!(of("tsgo", "linux-aarch64"), Some("lib/tsc"));
        assert_eq!(of("tsgo", "windows-x86_64"), Some("lib/tsc.exe"));
        for one_file in ["rust-analyzer", "ty", "marksman", "taplo"] {
            assert_eq!(of(one_file, "linux-x86_64"), None, "{one_file}");
        }
        assert_eq!((server("clangd").unwrap().args, server("tsgo").unwrap().args), (&[][..], &["--lsp", "--stdio"][..]));
        // Every server of the line rules' table is in the catalogue.
        for (name, _, _) in crate::rules::LSP_TREES {
            assert!(server(name).is_some(), "{name}");
        }
    }

    #[test]
    fn gopls_is_built_from_a_pinned_version() {
        assert_eq!(gopls_install_args(), ["install", "golang.org/x/tools/gopls@v0.25.0"]);
        assert!(server("gopls").is_none(), "gopls is no component");
    }

    #[test]
    fn only_a_bare_catalogue_name_is_a_server() {
        assert!(server("rust-analyzer").is_some());
        for c in ["", "rust-analyzer.exe", "/usr/bin/rust-analyzer", "./taplo", "Taplo", " taplo", "pyright-langserver"] {
            assert!(server(c).is_none(), "{c:?}");
        }
    }
}
