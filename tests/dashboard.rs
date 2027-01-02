mod clean_env;

use clean_env::CleanEnv;
use std::fs;
use std::process::{Command, Stdio};

fn dashboard(name: &str, var: (&str, &str)) -> (String, String, i32) {
    let root = std::env::temp_dir().join(format!("monot-screen-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join(".monot")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_monot"))
        .arg("dashboard")
        .clean_env()
        .env("HOME", &root)
        .env("TZ", "Asia/Kolkata")
        .env(var.0, var.1)
        .stdin(Stdio::piped())
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (
        text(out.stdout),
        text(out.stderr),
        out.status.code().unwrap(),
    )
}

#[test]
fn a_dumb_terminal_gets_the_term_message() {
    let (out, err, code) = dashboard("dumb", ("TERM", "dumb"));
    assert_eq!(
        err,
        "monot: dashboard needs a terminal that can move the cursor, and TERM is dumb\n"
    );
    assert_eq!((out.as_str(), code), ("", 1));
}

#[test]
fn a_pipe_gets_the_terminal_message_even_with_monot_off() {
    let (out, err, code) = dashboard("pipe", ("MONOT", "0"));
    assert_eq!(
        err,
        "monot: dashboard needs a terminal; run monot dashboard in your own terminal, not through a pipe or a coding agent's tool\n"
    );
    assert_eq!((out.as_str(), code), ("", 1));
}
