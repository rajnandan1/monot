//! The plugin that OpenCode loads, run by Node with a made-up OpenCode around it and the real program behind it.
mod opencode;

use opencode::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::process::Command;

const ASK: &str = "please continue with the next thing on the list for today";

fn drive(w: &World, story: &str) -> Value {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/opencode/plugin.mjs");
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap()).map(|dir| dir.join("node")).find(|p| p.is_file()).expect("node on PATH");
    let out = Command::new(node).arg(script).args([S1, ASK, story]).clean_env().envs(w.env.iter().cloned()).current_dir(&w.folder).output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)))
}

/// Where the plugin looks for the program first.
fn program(w: &World) -> std::path::PathBuf {
    let dir = w.home.join(".local/bin");
    fs::create_dir_all(&dir).unwrap();
    dir.join("monot")
}

#[test]
fn the_plugin_connects_each_hook_job_and_model_call_to_the_program() {
    let mut w = World::new("plugin");
    symlink(env!("CARGO_BIN_EXE_monot"), program(&w)).unwrap();
    w.set("WAIT_PICK", "1");
    w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump waits for a flush", "PLANTED-PICK flush it.");
    w.session(S1);
    w.turn(S1, 0, "an older turn about the walrus", &[text("Done.")]);
    // The row of the prompt, which OpenCode writes after the prompt hook and before the first tool call.
    w.user(S1, "msg_p", START + 60_000, ASK);
    w.change(S1, "time_archived", START);
    let did = drive(&w, "");
    let step = |name: &str| did["steps"][name].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect::<Vec<_>>().join("\n");
    assert!(step("prompt").contains("tools.monot.history"), "{did}");
    assert_eq!((&did["unchanged"], step("context").as_str(), step("other").as_str(), step("again").as_str()), (&json!(true), "", "", ""));
    assert!(step("tool").contains("PLANTED-PICK"), "the pick that the plugin called for comes with the tool call: {did}");
    for message in did["steps"].as_object().unwrap().values().flat_map(|s| s.as_array().unwrap()) {
        let want = (json!(S1), json!({"source": "monot"}), json!(false));
        assert_eq!((message["sessionID"].clone(), message["metadata"].clone(), message["resume"].clone()), want, "{message}");
    }
    assert_eq!(did["calls"][0]["model"], json!({"providerID": "acme", "id": "made-up-model"}));
    assert!(did["calls"][0]["prompt"].as_str().unwrap().contains(ASK));
    assert!(did["calls"][1]["prompt"].as_str().unwrap().contains("an older turn about the walrus"), "the archived session is read: {did}");
    let extract = w.log_of("extract");
    assert_eq!(extract[0]["stop"], "opencode: made-up limit", "{extract:?}");
    assert!(step("usage").contains("/monot off") && step("off").contains("Monot is off in this session from now on."), "{did}");
    assert_eq!((&did["mcp"]["type"], &did["command"]), (&json!("local"), &json!("monot")));
    assert!(did["mcp"]["command"][2].as_str().unwrap().ends_with("exec monot mcp --opencode"));
    assert!(w.log_of("error").is_empty(), "{:?}", w.log_of("error"));
}

#[test]
fn a_session_that_is_archived_after_a_restart_is_read_without_a_new_prompt() {
    let w = World::new("plugin-restart");
    symlink(env!("CARGO_BIN_EXE_monot"), program(&w)).unwrap();
    w.session(S1);
    w.live(S1, 0, "an older turn about the walrus", "Done.");
    w.change(S1, "time_archived", START);
    let did = drive(&w, "archived after a restart");
    assert!(did["calls"][0]["prompt"].as_str().is_some_and(|p| p.contains("an older turn about the walrus")), "{did}");
}

#[test]
fn each_prompt_of_a_request_gets_its_pick_and_the_end_of_a_turn_can_tell_the_user_something() {
    let w = World::new("plugin-two");
    symlink(env!("CARGO_BIN_EXE_monot"), program(&w)).unwrap();
    w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump waits for a flush", "Flush it.");
    w.session(S1);
    // A turn that ended well and shows no answer.
    w.user(S1, "msg_p", now(), ASK);
    let did = drive(&w, "three prompts");
    let calls = did["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2, "a prompt that OpenCode rejected goes to no model: {did}");
    assert!(!did["calls"].to_string().contains("REJECTED"), "{did}");
    assert!(calls.iter().all(|c| c["model"] == json!({"providerID": "acme", "id": "made-up-model"})), "{did}");
    let told = |name: &str| did["steps"][name].to_string().contains("Monot cannot read the sessions of OpenCode 2.7.0");
    assert_eq!((told("second"), told("third"), told("fourth")), (false, true, false), "{did}");
}

/// The real program behind a script that runs `before` first.
fn wrapped(w: &World, before: &str) {
    let path = program(w);
    fs::write(&path, format!("#!/bin/sh\n{before}\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_monot"))).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_pick_that_starts_after_its_request_still_gets_the_model_of_that_request() {
    let w = World::new("plugin-late");
    // The plugin waits 5 s for a hook.
    wrapped(&w, "[ \"$1\" = recall ] && sleep 5.3");
    w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump waits for a flush", "Flush it.");
    w.session(S1);
    let did = drive(&w, "late recall");
    assert_eq!(did["calls"][0]["model"], json!({"providerID": "acme", "id": "made-up-model"}), "{did}");
}

#[test]
fn after_a_compaction_the_program_runs_before_each_step_only_until_the_summary_is_in_use() {
    let w = World::new("plugin-compacted");
    wrapped(&w, "echo \"$1\" >> \"$HOME/ran\"");
    w.session(S1);
    w.turn(S1, 0, "an older turn about the walrus", &[text("Done.")]);
    let handoffs = || {
        drive(&w, "compacted");
        let ran = fs::read_to_string(w.home.join("ran")).unwrap();
        fs::remove_file(w.home.join("ran")).unwrap();
        ran.lines().filter(|l| *l == "handoff").count()
    };
    assert_eq!(handoffs(), 2, "no summary is in the database");
    w.write(&format!("off/{S1}"), "");
    assert_eq!(handoffs(), 1, "nothing will ever come");
}

#[test]
fn a_missing_or_old_program_is_told_once_and_stops_nothing() {
    for old in [false, true] {
        let w = World::new(&format!("plugin-old-{old}"));
        if old {
            // Monot 0.42.2 prints nothing for a line that it does not know.
            let path = program(&w);
            fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let did = drive(&w, "");
        let off = "Monot is off in OpenCode. Install or update it: curl -fsSL https://raw.githubusercontent.com/rajnandan1/monot/main/install.sh | sh";
        assert_eq!(did["steps"]["prompt"][0]["description"], off, "{did}");
        for later in ["context", "tool", "again", "off"] {
            assert_eq!(did["steps"][later], json!([]), "{later}: {did}");
        }
        assert!(!w.monot().exists());
    }
}
