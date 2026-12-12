//! orbit: prints the services of a config file as a table.

mod config;
mod table;

use std::process::ExitCode;
use std::{env, fs};

use config::Service;
use table::Table;

/// Builds the table of services, sorted by name.
fn service_table(mut services: Vec<Service>) -> Table {
    services.sort_by(|a, b| a.name.cmp(&b.name));
    let mut table = Table::new(&["NAME", "HOST", "PORT"]);
    for service in services {
        table.push(vec![service.name, service.host, service.port.to_string()]);
    }
    table
}

fn run(path: &str) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let services = config::parse(&text).map_err(|e| format!("{path}: {e}"))?;
    Ok(service_table(services).render())
}

fn main() -> ExitCode {
    let path = env::args().nth(1).unwrap_or_else(|| "orbit.conf".to_string());
    match run(&path) {
        Ok(output) => {
            print!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("orbit: {message}");
            ExitCode::FAILURE
        }
    }
}
