//! The model calls that Monot makes for OpenCode sessions, through the plugin: extraction, picks and the import.
mod opencode;

use opencode::*;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, Write};
use std::time::Duration;

const ASK: &str = "Why is the walrus dump blank?";
const ANSWER: &str = "src/walrus.py never flushes.";
const FORK: &str = "ses_00000000000000000000000003";

fn world(name: &str) -> World {
    let w = World::new(name);
    w.write("extract.toml", "pick = true\n");
    w.session(S1);
    w
}

fn facts(facts: &[Value]) -> Value {
    json!({"text": json!({"facts": facts}).to_string()})
}

fn fact(name: &str, text: &str) -> Value {
    json!({"type": "gotcha", "name": name, "description": text, "body": text, "scope": "repo", "said": "", "unchecked": false, "directs": false})
}

/// Runs the extraction worker with these answers, and returns the calls that it made.
fn work(w: &World, answers: &[Value]) -> Vec<Value> {
    let mut answers = answers.iter();
    let lines = w.plugin(&["extract", "--job", "--opencode"], &Value::Null, |_| answers.next().expect("one more call than answers").clone());
    lines.into_iter().filter(|l| l["prompt"].is_string()).collect()
}

fn prompt_of(call: &Value) -> &str {
    call["prompt"].as_str().unwrap()
}

fn memory(w: &World, stem: &str) -> String {
    w.read(&format!("repos/{APP}/{stem}.md"))
}

/// The pick job of a prompt, with the model of its first request, as the plugin starts it.
fn pick(w: &World, model: &str, answer: Value) -> Vec<Value> {
    let input = json!({"session_id": S1, "prompt_id": "msg_p", "prompt": "Why is the walrus dump blank today?", "cwd": w.folder,
                       "transcript_path": w.transcript(S1), "coding_agent": "opencode", "model": model});
    let lines = w.plugin(&["pick", "--job", "--opencode"], &input, |_| answer.clone());
    lines.into_iter().filter(|l| l["prompt"].is_string()).collect()
}

#[test]
fn an_extraction_call_goes_through_the_plugin_with_the_model_of_the_session() {
    let w = world("extract");
    w.live(S1, 0, ASK, ANSWER);
    let text = "The walrus dump in src/walrus.py is blank without a flush.";
    let calls = work(&w, &[facts(&[fact("walrus-dump-blank", text)])]);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["model"], json!({"providerID": "acme", "id": "made-up-model"}));
    let sent = prompt_of(&calls[0]);
    assert!(sent.contains("[user] Why is the walrus dump blank?") && sent.contains("Session date: 2026-01-05"), "{sent}");
    assert!(!sent.contains("Claude") && sent.contains("OpenCode"), "{sent}");
    let stored = memory(&w, "walrus-dump-blank");
    assert!(stored.contains(text) && stored.contains(&format!("source: {S1} ")), "{stored}");
    let line = &w.log_of("extract")[0];
    assert_eq!((&line["coding_agent"], &line["model"], &line["provider"], &line["new"]),
               (&json!("opencode"), &json!("acme/made-up-model"), &json!("opencode"), &json!(1)), "{line}");
    assert_eq!((&w.entry(S1)["cursor"], &line["from"]), (&line["to"], &json!(0)));
    assert_eq!(work(&w, &[]), Vec::<Value>::new(), "a read session gets no second call");
}

#[test]
fn every_opencode_system_text_names_opencode_and_no_agents_md_paragraph() {
    let w = world("texts");
    w.memory(&format!("repos/{APP}"), "walrus-flush", "gotcha", "The walrus dump in src/walrus.py needs a flush.", "It needs a flush.");
    w.live(S1, 0, ASK, ANSWER);
    let text = "The walrus dump in src/walrus.py is blank without a flush.";
    let mut calls = work(&w, &[facts(&[fact("walrus-dump-blank", text)]), json!({"text": r#"{"decisions": []}"#})]);
    calls.extend(pick(&w, "acme/made-up-model", json!({"text": r#"{"ids": []}"#})));
    assert_eq!(calls.len(), 3);
    for (call, own) in calls.iter().zip(["\"facts\"", "You keep a memory store", "You pick memories"]) {
        let sent = prompt_of(call);
        assert!(sent.contains(own) && !sent.contains("Claude") && !sent.contains("AGENTS.md instructions"), "{sent}");
    }
    assert!(prompt_of(&calls[2]).contains("Answer with one JSON object and nothing else"), "{}", prompt_of(&calls[2]));
}

#[test]
fn what_monot_put_into_a_session_is_never_extracted() {
    let w = world("own-text");
    w.memory(&format!("repos/{APP}"), "walrus-flush", "gotcha", "The walrus dump needs a flush", "PLANTED-RECALL");
    for i in 0..20 {
        w.memory(&format!("repos/{APP}"), &format!("other-{i}"), "gotcha", &format!("Queue {i} drains in order"), "Body.");
    }
    let given = w.prompt(S1, "msg_u", ASK);
    assert!(texts(&given).contains("PLANTED-RECALL"), "{given:?}");
    for (i, line) in given.iter().filter(|l| l["text"].is_string()).enumerate() {
        w.row(S1, "synthetic", &format!("msg_s{i}"), START, json!({"text": line["text"], "metadata": {"source": "monot"}}));
    }
    w.user(S1, "msg_u", START + 1, ASK);
    w.assistant(S1, "msg_a", START + 2, &[text(ANSWER)], json!({}));
    w.hook("capture", S1, json!({"ended": "idle"}));
    let sent = prompt_of(&work(&w, &[facts(&[])])[0]).to_string();
    let session = sent.split_once("Transcript:\n").unwrap().1;
    assert!(session.contains(ASK) && !session.contains("PLANTED-RECALL") && !session.contains("Monot:"), "{session}");
}

#[test]
fn the_cursor_reads_each_turn_once_through_going_back_and_a_fork() {
    let w = world("cursor");
    w.live(S1, 0, "first about the walrus", "One.");
    w.live(S1, 1, "second about the walrus", "Two.");
    assert_eq!(work(&w, &[facts(&[])]).len(), 1);

    // The user goes back to before the second prompt and asks something else: OpenCode deletes the rows and goes on counting.
    w.sql("DELETE FROM session_message WHERE session_id = ?1 AND id IN (?2, ?3, ?4)", [S1, &prompt_id(S1, 1), "msg_01a1", "msg_01i1"]);
    w.row(S1, "agent-switched", "msg_gap", START + 100_000, json!({}));
    w.live(S1, 2, "third about the walrus", "Three.");
    let sent = prompt_of(&work(&w, &[facts(&[])])[0]).to_string();
    let (before, new) = sent.split_once("=== NEW TURNS ===").unwrap().1.split_once("=== NEW TURNS ===").map_or_else(
        || sent.rsplit_once("=== NEW TURNS ===").unwrap(), |_| sent.rsplit_once("=== NEW TURNS ===").unwrap());
    assert!(before.contains("first about") && !sent.contains("second about"), "{sent}");
    assert!(new.contains("third about") && !new.contains("first about"), "{new}");

    // A fork holds copies of the rows, and only its own are read.
    w.session(FORK);
    w.change(FORK, "fork_session_id", S1);
    w.change(FORK, "time_created", START + 200_000);
    w.user(FORK, "msg_c1", START, "first about the walrus");
    w.assistant(FORK, "msg_c2", START + 5_000, &[text("One.")], json!({}));
    w.hook("capture", FORK, json!({"ended": "idle"}));
    assert_eq!(work(&w, &[]), Vec::<Value>::new(), "the copies alone are nothing new");
    w.live(FORK, 5, "fourth about the walrus", "Four.");
    let calls = work(&w, &[facts(&[])]);
    let session = prompt_of(&calls[0]).split_once("Transcript:\n").unwrap().1;
    assert!(session.contains("fourth about") && !session.contains("first about"), "{session}");
}

#[test]
fn what_was_asked_while_the_server_ran_with_monot_0_is_never_read() {
    let mut w = world("hidden");
    w.live(S1, 0, "first about the walrus", "One.");
    w.set("MONOT", "0");
    w.live(S1, 1, "second about the walrus", "Two.");
    w.live(S1, 2, "third about the walrus", "Three.");
    w.set("MONOT", "");
    w.live(S1, 3, "fourth about the walrus", "Four.");
    w.memory(&format!("repos/{APP}"), "walrus-flush", "gotcha", "The walrus dump needs a flush.", "It needs a flush.");
    let calls = [work(&w, &[facts(&[])]), pick(&w, "acme/made-up-model", json!({"text": r#"{"ids": []}"#}))].concat();
    assert_eq!(calls.len(), 2);
    for sent in calls.iter().map(prompt_of) {
        assert!(sent.contains("first about") && sent.contains("One.") && sent.contains("fourth about") && sent.contains("Four."), "{sent}");
        assert!(!sent.contains("second about") && !sent.contains("Two.") && !sent.contains("third about"), "{sent}");
    }
}

#[test]
fn a_step_that_still_runs_is_read_after_it_ended() {
    let w = world("open-step");
    w.live(S1, 0, ASK, ANSWER);
    w.user(S1, "msg_u2", START + 60_000, "and the seal export?");
    w.row(S1, "assistant", "msg_a2", START + 61_000, json!({"content": [text("half")], "model": {"id": "made-up-model", "providerID": "acme"}, "time": {"created": START + 61_000}}));
    let first = work(&w, &[facts(&[])]);
    assert!(!prompt_of(&first[0]).contains("half"), "{first:?}");
    w.sql("UPDATE session_message SET data = ?1 WHERE id = 'msg_a2'",
          [json!({"content": [text("The seal export is whole.")], "model": {"id": "made-up-model", "providerID": "acme"}, "time": {"created": START + 61_000, "completed": START + 65_000}}).to_string()]);
    let second = work(&w, &[facts(&[])]);
    assert!(prompt_of(&second[0]).contains("The seal export is whole."), "{second:?}");
}

#[test]
fn opencode_model_counts_only_for_the_provider_of_the_session() {
    for (set, want) in [("acme/small", "small"), ("other/small", "made-up-model"), ("", "made-up-model")] {
        let w = world(&format!("model-{want}-{}", set.len()));
        w.write("extract.toml", &format!("model = \"claude-opus-5-5\"\nopencode_model = \"{set}\"\npick = true\n"));
        w.live(S1, 0, ASK, ANSWER);
        let calls = work(&w, &[facts(&[])]);
        assert_eq!(calls[0]["model"], json!({"providerID": "acme", "id": want}), "{set}");
        w.memory(&format!("repos/{APP}"), "walrus-flush", "gotcha", "The walrus dump needs a flush", "It needs a flush.");
        let picks = pick(&w, "acme/made-up-model", json!({"text": r#"{"ids": []}"#}));
        assert_eq!(picks[0]["model"], json!({"providerID": "acme", "id": want}), "{set}");
        let picks = pick(&w, "third/big/with-slash", json!({"text": r#"{"ids": []}"#}));
        assert_eq!(picks[0]["model"], json!({"providerID": "third", "id": "big/with-slash"}), "a pick goes where the prompt goes");
    }
}

fn credential(w: &World, id: &str, active: bool, at: i64) {
    w.sql("INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated) VALUES (?1, 'acme', ?1, '{}', ?2, ?3, ?3)",
          rusqlite::params![id, active, at]);
}

#[test]
fn a_session_of_another_login_waits_and_one_log_line_counts_the_sessions_that_wait() {
    let w = world("account");
    credential(&w, "cred_old", false, 1);
    credential(&w, "cred_new", true, 2);
    for (sid, login) in [(S1, "cred_old"), (S2, "cred_old"), (FORK, "cred_new")] {
        if sid != S1 {
            w.session(sid);
        }
        w.live(sid, 0, ASK, ANSWER);
        w.sql("UPDATE session_message SET data = json_set(data, '$.credentialID', ?2) WHERE session_id = ?1 AND type = 'assistant'", [sid, login]);
    }
    let calls = work(&w, &[facts(&[])]);
    assert_eq!(calls.len(), 1, "only the session of the active login");
    let line = w.log_of("extract").into_iter().find(|l| l["skip"] == "account").unwrap();
    assert_eq!((&line["sessions"], &line["coding_agent"]), (&json!(2), &json!("opencode")), "{line}");
    assert_eq!((&w.entry(S1)["cursor"], &w.entry(S2)["cursor"]), (&json!(0), &json!(0)));
    let log = w.read("log/monot.jsonl");
    assert!(!log.contains("cred_"), "no id of a login is logged: {log}");
}

#[test]
fn a_session_with_a_key_of_the_environment_waits_once_its_provider_has_a_login() {
    let w = world("env-key");
    w.live(S1, 0, ASK, ANSWER);
    credential(&w, "cred_new", true, 2);
    assert_eq!(work(&w, &[]).len(), 0);
    w.sql("DELETE FROM credential", []);
    assert_eq!(work(&w, &[facts(&[])]).len(), 1);
}

#[test]
fn a_reply_that_the_user_took_back_does_not_choose_the_provider() {
    let w = world("taken-back");
    w.live(S1, 0, ASK, ANSWER);
    w.user(S1, "msg_other", START + 60_000, "and with this model?");
    w.assistant(S1, "msg_other_a", START + 61_000, &[text("Yes.")], json!({"model": {"id": "x", "providerID": "other"}}));
    w.change(S1, "revert", json!({"messageID": "msg_other"}).to_string());
    assert_eq!(work(&w, &[facts(&[])])[0]["model"], json!({"providerID": "acme", "id": "made-up-model"}));
}

#[test]
fn the_server_of_each_account_reads_only_its_own_sessions() {
    let mut w = world("servers");
    w.live(S1, 0, ASK, ANSWER);
    let first = w.other_server();
    w.session(S2);
    w.live(S2, 0, ASK, ANSWER);
    let held = fs::File::create(w.monot().join("extract").join(format!("lock-opencode-{}", fnv(&first.display().to_string())))).unwrap();
    held.lock().unwrap();
    assert_eq!(work(&w, &[facts(&[])]).len(), 1, "also while the worker of the other server runs");
    assert!(w.entry(S2)["cursor"].as_u64() > Some(0) && w.entry(S1)["cursor"] == 0);
    let old = "ses_00000000000000000000000004";
    let second = std::mem::replace(&mut w.db, first);
    w.session(old);
    w.turn(old, 0, "PLANTED-OTHER-SERVER", &[text(ANSWER)]);
    w.db = second;
    let lines = w.hook("recall", S2, json!({"prompt": "monot import"}));
    let input = lines.iter().find(|l| l["job"] == json!(["import", "--job"])).unwrap()["input"].clone();
    assert_eq!(w.plugin(&["import", "--job", "--opencode"], &input, |call| panic!("{call}")).len(), 0);
    assert_eq!(w.log_of("import")[0]["other_account"], 1, "{:?}", w.log_of("import"));
}

#[test]
fn a_waiting_fork_leaves_the_queue_when_the_user_turns_monot_off_in_its_parent() {
    let w = world("off-fork");
    w.live(S1, 0, ASK, ANSWER);
    w.session(FORK);
    w.change(FORK, "fork_session_id", S1);
    w.live(FORK, 1, ASK, ANSWER);
    w.hook("off", S1, json!({}));
    assert_eq!(w.entry(FORK)["cursor"], 0);
    assert_eq!(work(&w, &[]).len(), 0);
    assert_eq!(w.entry(FORK), Value::Null);
}

#[test]
fn a_session_that_is_turned_off_while_its_worker_or_its_pick_waits_goes_to_no_model() {
    let w = world("off-waiting");
    w.live(S1, 0, ASK, ANSWER);
    let run = fs::File::create(w.monot().join("extract/run.lock")).unwrap();
    run.lock().unwrap();
    std::thread::scope(|s| {
        let worker = s.spawn(|| work(&w, &[]).len());
        std::thread::sleep(Duration::from_millis(500));
        assert!(!worker.is_finished(), "the worker waits for the run of another one");
        w.hook("off", S1, json!({}));
        run.unlock().unwrap();
        assert_eq!(worker.join().unwrap(), 0);
    });
    w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump waits for a flush", "Flush it.");
    assert_eq!(pick(&w, "acme/made-up-model", json!({"text": r#"{"ids": []}"#})).len(), 0);
    assert_eq!(w.log_of("pick")[0]["skip"], "off");
}

#[test]
fn a_session_that_is_turned_off_during_a_model_call_saves_nothing_more() {
    for turned_off_in in [1, 2] {
        let w = world(&format!("off-call-{turned_off_in}"));
        // A memory like the new fact, so the worker makes a second call to compare them.
        w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump in src/walrus.py waits for a flush", "Flush it.");
        w.live(S1, 0, ASK, ANSWER);
        let mut calls = 0;
        w.plugin(&["extract", "--job", "--opencode"], &Value::Null, |_| {
            calls += 1;
            if calls == turned_off_in {
                w.hook("off", S1, json!({}));
            }
            match calls {
                1 => facts(&[fact("walrus-dump-blank", "The walrus dump in src/walrus.py is blank without a flush.")]),
                _ => json!({"text": r#"{"decisions": []}"#}),
            }
        });
        let line = &w.log_of("extract")[0];
        assert_eq!((calls, &line["skip"], &line["to"]), (turned_off_in, &json!("off"), &json!(0)), "{line}");
        assert!(!w.monot().join(format!("repos/{APP}/walrus-dump-blank.md")).exists(), "{line}");
    }
}

#[test]
fn a_database_that_cannot_be_reached_now_keeps_its_place_in_the_queue() {
    use std::os::unix::fs::PermissionsExt;
    let mut w = world("unreachable");
    w.live(S1, 0, ASK, ANSWER);
    // Monot is off in another session.
    w.write(&format!("off/{S2}"), "");
    let dir = w.db.parent().unwrap().to_path_buf();
    let mode = |mode| fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let calls = work(&w, &[]).len();
    w.set("MONOT_POLL", "1");
    let mut worker = w.spawn(&["extract", "--job", "--opencode"]);
    std::thread::sleep(Duration::from_secs(1));
    let ended = worker.try_wait().unwrap();
    mode(0o755);
    drop(worker.stdin.take());
    worker.wait().unwrap();
    assert_eq!((calls, &w.entry(S1)["cursor"], ended), (0, &json!(0), None), "the worker looks again later");
}

#[test]
fn an_import_takes_nothing_from_a_session_that_is_turned_off_while_it_runs() {
    let w = world("import-off");
    let [off, kept] = [(10, "PLANTED-OFF"), (11, "make the walrus dump flush twice")].map(|(n, ask)| {
        let sid = format!("ses_000000000000000000000001{n}");
        w.session(&sid);
        w.turn(&sid, 0, ask, &[text(ANSWER)]);
        sid
    });
    w.live(S1, 0, "which file is that", ANSWER);
    let lines = w.hook("recall", S1, json!({"prompt": "monot import"}));
    let input = lines.iter().find(|l| l["job"] == json!(["import", "--job"])).unwrap()["input"].clone();
    // The import has listed the sessions when it looks for this one in the queue, and there it waits.
    let queue = w.monot().join(format!("extract/{kept}.json"));
    let answer = json!({"facts": [{"lines": [1], "type": "decision", "name": "walrus-flush", "description": "The walrus dump flushes twice",
                                   "body": "The walrus dump flushes twice.", "scope": "repo", "said": "", "unchecked": false, "directs": false}]});
    assert!(std::process::Command::new("mkfifo").arg(&queue).status().unwrap().success());
    let calls = std::thread::scope(|s| {
        let import = s.spawn(|| {
            w.plugin(&["import", "--job", "--opencode"], &input, |_| {
                w.hook("off", &kept, json!({}));
                json!({"text": answer.to_string()})
            })
        });
        let held = fs::File::create(&queue).unwrap();
        fs::remove_file(&queue).unwrap();
        w.hook("off", &off, json!({}));
        drop(held);
        import.join().unwrap()
    });
    let sent = prompt_of(&calls[0]);
    assert!(sent.contains("make the walrus dump flush twice") && !sent.contains("PLANTED"), "{sent}");
    assert_eq!(w.log_of("import")[0]["proposed"], 1);
    assert!(!w.monot().join(format!("repos/{APP}/walrus-flush.md")).exists());
}

#[test]
fn a_failed_call_is_a_strike_or_stops_the_run() {
    let cases = [
        // OpenCode says this also of each model of a provider without a login, which can come back.
        ("model", json!({"error": "Model not found: acme/gone"}), "stop", "opencode: Model not found"),
        ("window", json!({"error": "This request exceeds the context window"}), "strike", "context length"),
        ("limit", json!({"error": "You have hit your usage limit"}), "stop", "opencode: You have hit your usage limit"),
        ("network", json!({"error": "fetch failed"}), "stop", "opencode: fetch failed"),
    ];
    for (name, answer, class, why) in cases {
        let w = world(&format!("fail-{name}"));
        w.live(S1, 0, ASK, ANSWER);
        work(&w, &[answer]);
        let line = &w.log_of("extract")[0];
        assert!(line[class].as_str().is_some_and(|s| s.starts_with(why)), "{name}: {line}");
        assert_eq!(w.entry(S1)["cursor"], 0, "{name}");
        assert_eq!(w.entry(S1)["strikes"].as_u64().unwrap_or(0), u64::from(class == "strike"), "{name}");
    }
    // An answer in a code fence is the JSON that was asked for, and other text is asked for once more.
    let w = world("fence");
    w.live(S1, 0, ASK, ANSWER);
    let fenced = json!({"text": "```json\n{\"facts\": []}\n```"});
    assert_eq!(work(&w, &[json!({"text": "I found nothing."}), fenced]).len(), 2);
    assert_eq!(w.log_of("extract")[0]["strike"], Value::Null);
}

#[test]
fn a_model_that_fails_does_not_keep_the_sessions_of_another_model_waiting() {
    let w = world("other-model");
    let ids: Vec<String> = (1..=5).map(|n| format!("ses_000000000000000000000002{n:02}")).collect();
    for (n, sid) in ids.iter().enumerate() {
        w.session(sid);
        w.live(sid, 0, ASK, ANSWER);
        let model = json!({"id": "m", "providerID": if n < 4 { "gone" } else { "acme" }}).to_string();
        w.sql("UPDATE session_message SET data = json_set(data, '$.model', json(?1), '$.time.completed', ?2) WHERE session_id = ?3 AND type = 'assistant'",
              rusqlite::params![model, START + n as i64, sid]);
    }
    let lines = w.plugin(&["extract", "--job", "--opencode"], &Value::Null, |call| match call["model"]["providerID"].as_str() {
        Some("gone") => json!({"error": "Model not found: gone/m"}),
        _ => facts(&[]),
    });
    let asked: Vec<&str> = lines.iter().filter_map(|l| l["model"]["providerID"].as_str()).collect();
    assert_eq!(asked, ["gone", "gone", "acme"]);
    let done: Vec<bool> = ids.iter().map(|sid| w.entry(sid)["cursor"] != 0).collect();
    assert_eq!(done, [false, false, false, false, true]);
    assert_eq!(w.entry(&ids[0])["strikes"].as_u64().unwrap_or(0), 0);
}

#[test]
fn a_worker_with_a_failed_model_ends_so_that_the_next_one_tries_it_again() {
    let mut w = world("ends-after-a-stop");
    w.live(S1, 0, ASK, ANSWER);
    // The user still works in this one, so a worker without a failure looks again later.
    w.session(S2);
    w.live(S2, 0, ASK, ANSWER);
    w.sql("UPDATE session_message SET data = json_set(data, '$.time.completed', ?1) WHERE type = 'assistant' AND session_id = ?2", rusqlite::params![now(), S2]);
    w.set("MONOT_POLL", "1");
    let mut worker = w.spawn(&["extract", "--job", "--opencode"]);
    let mut stdin = worker.stdin.take().unwrap();
    let mut call = String::new();
    std::io::BufReader::new(worker.stdout.take().unwrap()).read_line(&mut call).unwrap();
    let id = &serde_json::from_str::<Value>(&call).unwrap()["id"];
    writeln!(stdin, "{}", json!({"id": id, "error": "You have hit your usage limit"})).unwrap();
    wait_for("the end of the worker", || worker.try_wait().unwrap().is_some());
}

#[test]
fn a_job_ends_with_the_server_that_runs_it() {
    let mut w = world("server-ends");
    w.live(S1, 0, ASK, ANSWER);
    let end = |w: &World| {
        let mut child = w.spawn(&["extract", "--job", "--opencode"]);
        std::thread::sleep(Duration::from_millis(300));
        assert!(child.try_wait().unwrap().is_none(), "the worker waits for its answer");
        drop(child.stdin.take());
        wait_for("the end of the worker", || child.try_wait().unwrap().is_some());
    };
    end(&w);
    let line = &w.log_of("extract")[0];
    assert_eq!((&line["stop"], &w.entry(S1)["cursor"]), (&json!("opencode: the server stopped"), &json!(0)), "{line}");
    // Also a worker that waits for a session that is not quiet yet.
    w.set("MONOT_POLL", "1");
    w.sql("UPDATE session_message SET data = json_set(data, '$.time.completed', ?1) WHERE type = 'assistant'", [now()]);
    end(&w);
}

#[test]
fn an_archived_session_is_read_at_once_and_a_running_one_after_30_minutes() {
    let w = world("archived");
    w.live(S1, 0, ASK, ANSWER);
    w.sql("UPDATE session_message SET data = json_set(data, '$.time.completed', ?1) WHERE type = 'assistant'", [now()]);
    assert_eq!(work(&w, &[]).len(), 0);
    w.change(S1, "time_archived", now());
    assert_eq!(work(&w, &[facts(&[])]).len(), 1);
}

#[test]
fn each_worker_takes_only_its_own_sessions_under_its_own_lock() {
    let w = world("workers");
    w.live(S1, 0, ASK, ANSWER);
    let codex = json!({"transcript": w.root.join("c.jsonl"), "identity": APP, "folder": w.folder, "cursor": 0, "ended": true, "coding_agent": "codex"});
    fs::write(w.root.join("c.jsonl"), "{}\n").unwrap();
    w.write("extract/C1.json", &codex.to_string());
    let locked = |name: &str| {
        let file = fs::File::create(w.monot().join("extract").join(name)).unwrap();
        file.lock().unwrap();
        file
    };
    let held = locked(&format!("lock-opencode-{}", fnv(&w.db.display().to_string())));
    assert_eq!(work(&w, &[]).len(), 0, "a second OpenCode worker does nothing");
    drop(held);
    let _held = (locked("lock"), locked("lock-codex"));
    assert_eq!(work(&w, &[facts(&[])]).len(), 1);
    assert_eq!(w.entry("C1")["cursor"], 0);
}

#[test]
fn a_long_session_leaves_out_its_oldest_read_turns() {
    let w = world("long");
    let names = ["one", "two", "three", "four", "five", "six"];
    for (n, name) in names.iter().enumerate() {
        w.live(S1, n as i64, &format!("Look at the {name} file."), &format!("{name} {}", "x".repeat(90_000)));
        if n == 2 || n == 4 {
            work(&w, &[facts(&[])]);
        }
    }
    let sent = prompt_of(&work(&w, &[facts(&[])])[0]).to_string();
    let session = sent.split_once("Transcript:\n").unwrap().1;
    assert!(session.len() <= 400_000, "{}", session.len());
    let held = names.map(|n| session.contains(&format!("the {n} file.")));
    assert_eq!(held, [false, false, true, true, true, true]);
}

#[test]
fn a_pick_that_was_made_waits_for_the_next_tool_call_and_reaches_the_model_once() {
    let w = world("pick");
    w.memory(&format!("repos/{APP}"), "walrus-dump", "gotcha", "The walrus dump waits for a flush", "PLANTED-PICK flush it.");
    let ask = "please continue with the next thing on the list for today";
    let lines = w.prompt(S1, "msg_p", ask);
    let mut input = lines.iter().find(|l| l["job"] == json!(["pick", "--job"])).unwrap()["input"].clone();
    input["model"] = json!("acme/made-up-model");
    let calls = w.plugin(&["pick", "--job", "--opencode"], &input, |_| json!({"text": r#"{"ids": ["m1"]}"#}));
    assert!(calls[0]["prompt"].as_str().unwrap().contains(ask), "{calls:?}");
    let line = &w.log_of("pick")[0];
    assert_eq!((&line["prompt_id"], &line["coding_agent"], &line["skip"]), (&json!("msg_p"), &json!("opencode"), &Value::Null), "{line}");
    w.user(S1, "msg_p", START, ask);
    let shell = json!({"tool": "shell", "tool_input": {"command": "ls"}, "status": "completed"});
    assert!(texts(&w.hook("deliver", S1, shell.clone())).contains("PLANTED-PICK"));
    assert_eq!(texts(&w.hook("deliver", S1, shell)), "");
}

#[test]
fn an_import_reads_the_old_sessions_of_this_provider_and_login_with_the_model_of_the_session() {
    let w = world("import");
    let old = |n: usize, extra: Value, ask: &str| {
        let sid = format!("ses_000000000000000000000001{n:02}");
        w.session(&sid);
        w.user(&sid, &format!("msg_u{n}"), START, ask);
        w.assistant(&sid, &format!("msg_a{n}"), START + 1, &[text(ANSWER)], extra);
        sid
    };
    credential(&w, "cred_old", false, 1);
    credential(&w, "cred_new", true, 2);
    old(10, json!({"credentialID": "cred_new"}), "make the walrus dump flush twice");
    old(11, json!({"model": {"id": "x", "providerID": "other"}}), "PLANTED-OTHER-PROVIDER");
    old(12, json!({"credentialID": "cred_old"}), "PLANTED-OTHER-LOGIN");
    let run = old(13, json!({}), "PLANTED-RUN");
    w.sql("UPDATE session_message SET data = json_set(data, '$.files', json('[]')) WHERE session_id = ?1 AND type = 'user'", [&run]);
    let child = old(14, json!({}), "PLANTED-SUBAGENT");
    w.change(&child, "parent_id", S1);
    w.claude_transcript("cccccccc-0000-4000-8000-000000000001", "cli", "2026-01-05T10:00:00.000Z", "PLANTED-CLAUDE", "Yes.");

    w.live(S1, 0, "which file is that", ANSWER);
    let lines = w.hook("recall", S1, json!({"prompt": "monot import"}));
    let input = lines.iter().find(|l| l["job"] == json!(["import", "--job"])).unwrap()["input"].clone();
    assert!(notices(&lines)[0].starts_with("Monot is reading this repo's old sessions in the background."), "{lines:?}");
    let answer = json!({"facts": [{"lines": [1], "type": "decision", "name": "walrus-flush", "description": "The walrus dump flushes twice",
                                   "body": "The walrus dump flushes twice.", "scope": "repo", "said": "", "unchecked": false, "directs": false}]});
    let calls = w.plugin(&["import", "--job", "--opencode"], &input, |_| json!({"text": answer.to_string()}));
    let sent = prompt_of(&calls[0]);
    assert!(sent.contains("make the walrus dump flush twice") && !sent.contains("PLANTED") && sent.contains("from many OpenCode sessions"), "{sent}");
    assert_eq!(calls[0]["model"], json!({"providerID": "acme", "id": "made-up-model"}));
    assert!(memory(&w, "walrus-flush").contains("The walrus dump flushes twice."));
    let told = w.live(S1, 1, "and the seal export?", "Whole.");
    let told = notices(&told).join("\n");
    assert!(told.contains("It left out 2 OpenCode sessions that used another provider or login than this session."), "{told}");
}

#[test]
fn a_terminal_with_monot_only_in_opencode_is_sent_to_a_session_for_the_import() {
    let w = World::new("import-terminal");
    w.install(false, false, true);
    let out = w.command(&["import"]).output().unwrap();
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.starts_with("To import this repo's old OpenCode sessions, type monot import in an OpenCode session."), "{said}");
    assert!(!w.monot().exists(), "no import started");
}

#[test]
fn the_import_of_codex_starts_from_a_terminal_also_with_monot_in_opencode() {
    let w = World::new("import-codex");
    w.install(false, true, true);
    let said = w.run(&["import", "--codex"], "");
    assert!(said.starts_with("Monot is reading this repo's old sessions in the background."), "{said}");
}

#[test]
fn the_import_command_works_in_a_new_session_and_leaves_nothing_for_the_next_prompt() {
    let w = world("import-new");
    w.session(S2);
    w.turn(S2, 0, "make the walrus dump flush twice", &[text(ANSWER)]);
    w.change(S1, "model", json!({"id": "chosen-model", "providerID": "acme"}).to_string());
    let lines = w.hook("recall", S1, json!({"prompt": "monot import", "command": true}));
    assert!(notices(&lines).last().unwrap().starts_with("Monot is reading") && !texts(&lines).contains("Say only that"), "{lines:?}");
    let input = lines.iter().find(|l| l["job"] == json!(["import", "--job"])).unwrap()["input"].clone();
    let calls = w.plugin(&["import", "--job", "--opencode"], &input, |_| facts(&[]));
    assert_eq!(calls[0]["model"], json!({"providerID": "acme", "id": "chosen-model"}));
    assert!(prompt_of(&calls[0]).contains("make the walrus dump flush twice"));
}

#[test]
fn the_answer_to_a_typed_import_is_no_part_of_the_turn_before_it() {
    let w = world("import-after");
    w.live(S1, 0, ASK, ANSWER);
    let record = w.record("feat--x");
    w.live(S1, 1, "monot import", "PLANTED-ACKNOWLEDGED");
    assert_eq!(w.record("feat--x"), record);
    let sent = work(&w, &[facts(&[])]);
    assert!(prompt_of(&sent[0]).contains(ANSWER) && !prompt_of(&sent[0]).contains("PLANTED"), "{sent:?}");
}

#[test]
fn a_typed_import_leaves_no_turn_that_a_later_run_could_read() {
    let w = world("import-turn");
    let typed = "monot import";
    let told = texts(&w.prompt(S1, "msg_i", typed));
    assert!(told.contains("The user asked Monot, not you, for this import"), "{told}");
    w.user(S1, "msg_i", START, typed);
    w.assistant(S1, "msg_ia", START + 1, &[text("Monot imports the old sessions.")], json!({}));
    w.hook("capture", S1, json!({"ended": "idle"}));
    assert_eq!(w.record("feat--x"), "");
    assert_eq!(work(&w, &[]).len(), 0);
}

#[test]
fn an_opencode_that_is_told_to_read_no_claude_file_gets_none_checked() {
    let mut w = world("need-no-claude");
    w.set("OPENCODE_DISABLE_CLAUDE_CODE_PROMPT", "true");
    for i in 0..40 {
        let text = format!("Habit {i:02} {}", "is written out at length ".repeat(10));
        w.memory(&format!("repos/{APP}"), &format!("rule-{i:02}"), "preference", &text, "A rule.");
    }
    fs::write(w.folder.join("CLAUDE.md"), "Not read.\n").unwrap();
    fs::create_dir_all(w.home.join(".claude")).unwrap();
    fs::write(w.home.join(".claude/CLAUDE.md"), "Not read either.\n").unwrap();
    w.live(S1, 0, ASK, ANSWER);
    let calls = work(&w, &[json!({"text": r#"{"facts": [], "needed": []}"#}), json!({"text": r#"{"stated": [], "copies": []}"#})]);
    let check = prompt_of(&calls[1]);
    assert!(check.ends_with("\n\n## Files\n"), "{check}");
}

#[test]
fn an_opencode_run_counts_need_and_one_that_is_turned_off_does_not() {
    let w = world("need");
    for i in 0..40 {
        let text = format!("Habit {i:02} {}", "is written out at length ".repeat(10));
        w.memory(&format!("repos/{APP}"), &format!("rule-{i:02}"), "preference", &text, "A rule.");
    }
    fs::write(w.folder.join("AGENTS.md"), "Always follow rule 00.\n").unwrap();
    fs::write(w.folder.join("CLAUDE.md"), "OpenCode reads AGENTS.md first.\n").unwrap();
    for (path, text) in [(".config/opencode/AGENTS.md", "Answer first.\n"), (".claude/CLAUDE.md", "Not read beside it.\n")] {
        let path = w.home.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let marked = || json!({"text": r#"{"facts": [], "needed": ["h1"]}"#});
    w.live(S1, 0, ASK, ANSWER);
    let calls = work(&w, &[marked(), json!({"text": r#"{"stated": [], "copies": []}"#})]);
    let check = prompt_of(&calls[1]);
    let files = "\n\n## Files\n=== ~/.config/opencode/AGENTS.md\nAnswer first.\n\n=== AGENTS.md\nAlways follow rule 00.\n";
    assert!(check.ends_with(files), "{check}");
    let counted = w.read("needs.json");
    assert!(counted.contains(r#""seen":1"#), "{counted}");

    w.live(S1, 1, "and again", ANSWER);
    w.plugin(&["extract", "--job", "--opencode"], &Value::Null, |_| {
        w.hook("off", S1, json!({}));
        marked()
    });
    assert_eq!(w.log_of("extract").last().unwrap()["skip"], "off");
    assert_eq!(w.read("needs.json"), counted, "a run that was turned off counts nothing");
}

/// A world with team memory on and one memory, and the folder of the memory repo.
fn team_world(name: &str) -> (World, std::path::PathBuf) {
    let mut w = world(name);
    w.set("MONOT_TEAM_FILE", "1");
    let server = clean_env::team_on(&w.home, APP);
    let text = "The walrus dump in src/walrus.py is blank without a flush.";
    w.write(&format!("repos/{APP}/walrus-dump-blank.md"), &format!("---\nname: walrus-dump-blank\ndescription: {text}\nmetadata:\n  type: gotcha\nscope: {APP}\nsource: x 2026-01-01T00:00:00Z\n---\n\n{text}\n"));
    (w, server)
}

/// The items of a call, answered with "send" when `sends` says so.
fn checked(call: &Value, sends: impl Fn(&str) -> bool) -> Value {
    let items = prompt_of(call).split("<item id=\"").skip(1);
    let answers: Vec<Value> = items.map(|item| {
        let id = item.split('"').next().unwrap();
        let send = sends(item);
        json!({"id": id, "send": send, "why": if send { "code" } else { "habit" }})
    }).collect();
    json!({"text": json!({"answers": answers}).to_string()})
}

/// The team job of a session, as the plugin runs it. Gives its model calls.
fn team_job(w: &World, answer: impl FnMut(&Value) -> Value) -> Vec<Value> {
    let input = json!({"cwd": w.folder, "coding_agent": "opencode", "transcript_path": w.transcript(S1)});
    w.plugin(&["team", "--job", "--opencode"], &input, answer).into_iter().filter(|l| l["prompt"].is_string()).collect()
}

#[test]
fn an_extraction_gives_the_team_job_to_the_plugin() {
    let (w, _) = team_world("team-start");
    w.live(S1, 0, ASK, ANSWER);
    let mut answers = [facts(&[fact("seal-export", "The seal export stops at 150 rows in src/seal.py.")])].into_iter();
    let lines = w.plugin(&["extract", "--job", "--opencode"], &Value::Null, |_| answers.next().unwrap_or(json!({"text": r#"{"decisions": []}"#})));
    let job = lines.iter().find(|l| l["job"] == json!(["team", "--job"])).unwrap();
    assert_eq!(job["input"], json!({"cwd": w.folder, "coding_agent": "opencode", "transcript_path": w.transcript(S1)}));
}

#[test]
fn a_tested_opencode_model_checks_with_the_variant_xhigh() {
    let (w, server) = team_world("team-tested");
    w.live(S1, 0, ASK, ANSWER);
    w.write("extract.toml", &format!("opencode_model = \"acme/other\"\n{}", w.read("extract.toml")));
    w.sql("UPDATE session_message SET data = replace(replace(data, '\"made-up-model\"', '\"gpt-6-luna\"'), '\"acme\"', '\"openai\"')", []);
    let calls = team_job(&w, |call| checked(call, |_| true));
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["model"], json!({"providerID": "openai", "id": "gpt-6-luna", "variant": "xhigh"}), "a model of another provider reads nothing");
    let text = "The walrus dump in src/walrus.py is blank without a flush.";
    let item = format!("<item id=\"walrus-dump-blank\" repository=\"{APP}\" type=\"gotcha\">\n{text}\n\n{text}\n</item>");
    assert_eq!(prompt_of(&calls[0]), format!("{}\n\n{item}", include_str!("../src/team/check.txt")));
    assert!(clean_env::paths_of(&server).iter().any(|path| path.ends_with("/walrus-dump-blank.md")));
    assert!(team_job(&w, |_| panic!("nothing is new")).is_empty());
}

/// A model of another provider reads no memory, so only a model of the same one helps in the settings.
#[test]
fn a_model_that_fails_gets_the_name_of_a_tested_one_that_helps() {
    for (provider, setting, other, advice) in [
        ("openai", json!("opencode_model"), "openai/gpt-6-luna", "To use a tested model, write this line in "),
        ("acme", Value::Null, "openai/gpt-6-luna", "Monot needs an OpenCode session with a tested model, such as openai/gpt-6-luna.\n"),
        ("claude-agent", json!("opencode_model"), "claude-agent/claude-sonnet-5-5", "  opencode_model = \"claude-agent/claude-sonnet-5-5\"\n"),
    ] {
        let (w, _) = team_world("team-failed");
        w.live(S1, 0, ASK, ANSWER);
        w.sql(&format!("UPDATE session_message SET data = replace(data, '\"acme\"', '\"{provider}\"')"), []);
        assert_eq!(team_job(&w, |call| checked(call, |_| true)).len(), 2, "the test alone");
        let state: Value = serde_json::from_str(&w.read("team/state.json")).unwrap();
        assert_eq!(state["repos"][APP]["failed_model"], json!({"model": format!("{provider}/made-up-model"), "setting": setting, "other": other}));
        let text = w.run(&["team"], "");
        assert!(text.contains(&format!("The model {provider}/made-up-model did not pass Monot's test")) && text.contains(advice), "{text}");
    }
}

#[test]
fn an_opencode_model_without_the_variant_is_another_model_with_its_own_test() {
    let (w, server) = team_world("team-variant");
    w.live(S1, 0, ASK, ANSWER);
    let clean: Vec<Value> = serde_json::from_str(include_str!("../src/team/check.json")).unwrap();
    let is_clean = |item: &str| clean.iter().filter(|v| v["send"] == true).any(|v| item.contains(v["body"].as_str().unwrap())) || item.starts_with("walrus-dump-blank");
    let calls = team_job(&w, |call| if call["model"]["variant"] == "xhigh" { json!({"error": "Variant unavailable: xhigh"}) } else { checked(call, is_clean) });
    let variants: Vec<&Value> = calls.iter().map(|call| &call["model"]["variant"]).collect();
    assert_eq!(variants, [&json!("xhigh"), &Value::Null, &Value::Null, &Value::Null], "the test of the model in two calls, then the memory");
    assert!(clean_env::paths_of(&server).iter().any(|path| path.ends_with("/walrus-dump-blank.md")));

    // The next job knows both, and a session with Monot off calls nothing.
    w.memory(&format!("repos/{APP}"), "seal", "gotcha", "The seal export stops at 150 rows in src/seal.py.", "It stops.");
    let text = w.read(&format!("repos/{APP}/seal.md"));
    w.write(&format!("repos/{APP}/seal.md"), &if text.contains("scope: ") { text } else { text.replacen("\n---", &format!("\nscope: {APP}\n---"), 1) });
    w.write(&format!("off/{S1}"), "");
    assert!(team_job(&w, |_| panic!("Monot is off")).is_empty());
    fs::remove_dir_all(w.monot().join("off")).unwrap();
    assert_eq!(team_job(&w, |call| checked(call, |_| true)).len(), 1);
}
