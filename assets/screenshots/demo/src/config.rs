//! Reads the config file: one `name = host:port` entry per line.

use std::fmt;

/// One service entry of the config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub host: String,
    pub port: u16,
}

/// Why a line could not be read.
#[derive(Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// Parses the text of a config file. Blank lines and `#` comments are skipped.
pub fn parse(text: &str) -> Result<Vec<Service>, ParseError> {
    let mut services = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let error = |message| ParseError { line: index + 1, message };
        let (name, address) = line.split_once('=').ok_or_else(|| error("expected `name = host:port`"))?;
        let (host, port) = address.trim().rsplit_once(':').ok_or_else(|| error("expected `host:port`"))?;
        let port = port.parse().map_err(|_| error("the port is not a number"))?;
        services.push(Service { name: name.trim().to_string(), host: host.to_string(), port });
    }
    Ok(services)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entries_and_skips_comments() {
        let services = parse("# local\napi = 127.0.0.1:8080\n\n").unwrap();
        assert_eq!(services.len(), 1);
        assert_eq!(services[0].port, 8080);
    }

    #[test]
    fn reports_the_line_of_a_bad_port() {
        let error = parse("api = localhost:http\n").unwrap_err();
        assert_eq!(error.to_string(), "line 1: the port is not a number");
    }
}
