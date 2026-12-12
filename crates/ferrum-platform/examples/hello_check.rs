//! Windows Hello check: checks the properties the Vault's Windows Hello unlock relies on, on a
//! real Windows machine, with a throwaway credential (never the Vault's own).
//!
//!   cargo run -p ferrum-platform --features hello --example hello_check -- <command>
//!
//! Commands:
//!   status   is Windows Hello set up; does the check's credential exist
//!   create   make the check's credential (Windows Hello prompt); says TPM / software / unknown
//!   sign     sign a fixed challenge (prompt); prints a short fingerprint of the signature and
//!            compares it with the one saved by the first `sign` (same credential, same bytes:
//!            must be the same, also after a new terminal, a reboot and a PIN change)
//!   delete   delete the check's credential and the saved fingerprint
//!
//! Only a fingerprint (the first 8 bytes of SHA-256 over a domain label and the signature) is
//! printed or saved, never the signature. The saved file is next to the executable's temp
//! folder: %TEMP%\ferrum-hello-check.txt.

#[cfg(windows)]
fn main() {
    use ferrum_platform::hello;
    use sha2::{Digest, Sha256};

    const NAME: &str = "Ferrum Hello Check";
    const CHALLENGE: &[u8] = b"ferrum-hello-check fixed challenge v1";

    let saved = std::env::temp_dir().join("ferrum-hello-check.txt");
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let fingerprint = |sig: &[u8]| {
        let mut h = Sha256::new();
        h.update(b"ferrum-hello-check fingerprint");
        h.update(sig);
        h.finalize()[..8].iter().map(|b| format!("{b:02x}")).collect::<String>()
    };
    let result: Result<(), String> = match cmd.as_str() {
        "status" => (|| {
            println!("Windows Hello set up: {}", hello::available().map_err(|e| format!("{e:?}"))?);
            match std::fs::read_to_string(&saved) {
                Ok(f) => println!("saved fingerprint: {}", f.trim()),
                Err(_) => println!("saved fingerprint: none (run `sign`)"),
            }
            Ok(())
        })(),
        "create" => hello::create(NAME).map(|hw| println!("created \"{NAME}\"; key kept in: {hw:?}")).map_err(|e| format!("{e:?}")),
        "sign" => (|| {
            let sig = hello::sign(NAME, CHALLENGE).map_err(|e| format!("{e:?}"))?;
            let fp = fingerprint(&sig);
            println!("signature: {} bytes, fingerprint {fp}", sig.len());
            match std::fs::read_to_string(&saved) {
                Ok(prev) if prev.trim() == fp => println!("SAME as the saved fingerprint: PASS"),
                Ok(prev) => println!("DIFFERENT from the saved fingerprint {}: FAIL", prev.trim()),
                Err(_) => {
                    std::fs::write(&saved, &fp).map_err(|e| e.to_string())?;
                    println!("saved as the reference; run `sign` again to compare");
                }
            }
            Ok(())
        })(),
        "delete" => (|| {
            let had = hello::delete(NAME).map_err(|e| format!("{e:?}"))?;
            let _ = std::fs::remove_file(&saved);
            println!("{}", if had { "deleted the check's credential" } else { "there was no such credential" });
            Ok(())
        })(),
        _ => Err("usage: hello_check status | create | sign | delete".into()),
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("hello_check runs on Windows only");
}
