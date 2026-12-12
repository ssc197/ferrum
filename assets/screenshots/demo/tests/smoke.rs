use std::process::Command;

#[test]
fn prints_the_services_sorted_by_name() {
    let output = Command::new(env!("CARGO_BIN_EXE_orbit")).arg("orbit.conf").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let names: Vec<&str> = text.lines().skip(1).filter_map(|l| l.split_whitespace().next()).collect();
    assert_eq!(names, ["api", "auth", "metrics", "search"]);
}

#[test]
fn a_missing_file_is_an_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_orbit")).arg("missing.conf").output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr).unwrap().starts_with("orbit: missing.conf"));
}
