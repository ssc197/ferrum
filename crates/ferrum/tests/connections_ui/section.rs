use crate::connections_env::*;

#[test]
fn dump_state_has_connections_and_nothing_starts_at_startup() {
    let e = env();
    let (code, out) = run(&e, &format!("wait 300\n{}", dump(&e, "a.json")));
    assert_eq!(code, 0, "{out}");
    let st = state(&e, "a.json");
    assert_eq!(st["connections"]["started"], false);
    assert!(!conn_dir(&e).exists(), "nothing is created before first use");
}
