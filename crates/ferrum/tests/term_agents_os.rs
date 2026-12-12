//! Terminal agents: the start path on every OS (the
//! Windows decision). The editor is started with a cleared environment that still holds names
//! starting with `FERRUM_` (the harness's own directories). On Unix the child runs without any
//! of them (`TerminalConfig::env_remove`). On Windows an inherited name cannot be left out yet,
//! so the start is refused with a plain sentence and nothing runs (fail closed); the raw
//! `env_remove` error is never shown.

#[path = "term_env/mod.rs"]
mod term_env;

use serde_json::json;
use term_env::*;

fn pick(agent: &str) -> String {
    format!("cmd agent.test.welcome {{\"do\": \"pick\", \"agent\": \"{agent}\"}}\n")
}

#[test]
fn a_terminal_agent_starts_without_ferrum_names_or_not_at_all() {
    let e = env();
    let d = e.dir.path();
    let (argf, envf, mark) = (d.join("args"), d.join("env"), d.join("mark"));
    std::fs::write(&e.fake_script, format!("args-to {}\nenv-to {}\nmark {}\nread-key\n", argf.display(), envf.display(), mark.display())).unwrap();
    let mut def = fake_agent(&e.fake_script);
    def["args"] = json!([e.fake_script.to_string_lossy(), "%PATH%", "a&b", "\"q\""]);
    std::fs::write(&e.user, json!({"ferrum.agent.terminalAgents": [def]}).to_string()).unwrap();
    let end = if cfg!(windows) { "ended" } else { "running" };
    let st = run(
        &e,
        &format!(
            "wait-for 20000 /agent/terminal/agents/0/state != \"checking\"\n{}wait-for 20000 /modal/message == \"Start Fake CLI (terminal agent) in this folder?\"\nsettle\nadvance 500\n\
             scroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nscroll-at /modal/summary/listRect 20\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\n\
             wait-for 20000 /modal/message contains \"Ferrum does not know which files\"\nsettle\nadvance 500\nclick-at /modal/rects/0\nsettle\nwait-for 30000 /agent/terminal/chats/0/state == \"{end}\"\n",
            pick("term:fake")
        ),
    );
    let c = chat(&st, 0);
    assert!(!st.to_string().contains("env_remove"), "no raw error anywhere");
    if cfg!(windows) {
        assert_eq!(c["error"], ferrum::agent::termchat::WINDOWS_ENV_TEXT);
        assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 0);
        assert!(!mark.exists(), "nothing ran");
    } else {
        assert_eq!(st["agent"]["terminal"]["counts"]["spawns"], 1);
        assert_eq!(wait_file(&argf).unwrap(), format!("{}\n%PATH%\na&b\n\"q\"\n", e.fake_script.display()), "every argument as written");
        let env_text = wait_file(&envf).unwrap();
        assert!(!env_text.lines().any(|l| l.to_ascii_uppercase().starts_with("FERRUM_")), "{env_text}");
    }
}
