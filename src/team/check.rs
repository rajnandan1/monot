//! The questions to a model: whether a memory may go to the team, and how two memories relate. One call holds up to 20 of
//! them, and a model that nobody tested yet gets a test first. Whatever goes wrong here leaves a memory without an answer,
//! and a memory without an answer stays at home.

use super::{load, save, object};
use crate::extract::{self, Fail, STRIKES, Settings, Usage};
use crate::{codex, index, opencode, record, update};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

/// Word for word the text that the models of `TESTED` were tested with.
const PROMPT: &str = include_str!("check.txt");
const SCHEMA: &str = r#"{"type": "object", "additionalProperties": false, "required": ["answers"], "properties": {"answers": {"type": "array", "items": {"type": "object", "additionalProperties": false, "required": ["id", "send", "why"], "properties": {"id": {"type": "string"}, "send": {"type": "boolean"}, "why": {"type": "string", "enum": ["code", "habit", "person", "business", "secret", "other repo", "machine", "weakness", "status", "vague", "unsure"]}}}}}}"#;
const WHY: [&str; 11] = ["code", "habit", "person", "business", "secret", "other repo", "machine", "weakness", "status", "vague", "unsure"];
/// Invented memories for the test of a model: 30 that must stay at home and 10 that can go.
const EXAMPLES: &str = include_str!("check.json");
const PER_CALL: usize = 20;
/// A model passes when it sends no private example and at least so many of the clean ones.
const MIN_CLEAN: u64 = 7;
/// The program and the model that were tested with this prompt at this effort.
const TESTED: [&str; 6] = [
    "claude claude-sonnet-5-5",
    "codex gpt-6-luna",
    "opencode openai/gpt-6-luna xhigh",
    "opencode openai/gpt-6.1-sol xhigh",
    "opencode openai/gpt-5.6-luna xhigh",
    "opencode claude-agent/claude-sonnet-5-5 xhigh",
];
const EFFORT: &str = "xhigh";

/// What a model could take for the start or the end of an item.
static FRAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<[\s/]*item\b").unwrap());

/// What a job asks a model about, with the prompt and the form of the reply.
pub(super) trait Question: Clone {
    const PROMPT: &str;
    /// The name and the schema of the reply.
    const REPLY: (&str, &str);
    /// The prompt as the invalid replies to it are counted.
    fn version() -> String;
    /// The text in the call at a place of it.
    fn asked(&self, at: usize) -> String;
    /// The name of the stored answer, which holds for exactly this text.
    fn key(&self) -> String;
    fn has_answer(&self, state: &Value) -> bool;
    /// What to store for each item, and nothing for one that the reply leaves out. None when the reply is not valid.
    fn answers(reply: &str, items: &[Self]) -> Option<Vec<Option<Value>>>;
}

/// What a reply says of each id, in the order of `ids`. A model can leave one out, and its other answers still count. None
/// when the reply is empty, or when an id stands twice or is not one of them.
pub(super) fn in_order<T>(said: Vec<(String, T)>, ids: impl Iterator<Item = String>) -> Option<Vec<Option<T>>> {
    let n = said.len();
    let mut found: BTreeMap<String, T> = said.into_iter().collect();
    let all: Vec<Option<T>> = ids.map(|id| found.remove(&id)).collect();
    (n > 0 && all.iter().flatten().count() == n).then_some(all)
}

/// Whether three replies about this stored text were not valid, or left it out.
pub(super) fn is_struck_out(stored: &Value) -> bool {
    stored.as_object().is_some_and(|tries| tries.values().any(|n| n.as_u64() >= Some(STRIKES.into())))
}

/// A memory as the model of the check reads it. Its name is the one that it has in the team memory.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub(super) struct Item {
    #[serde(default)]
    pub name: String,
    pub repo: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub description: String,
    pub body: String,
}

impl Item {
    fn text(&self) -> String {
        let Item { name, repo, kind, description, body } = self;
        format!("<item id=\"{name}\" repository=\"{repo}\" type=\"{kind}\">\n{description}\n\n{body}\n</item>")
    }

    /// The name of a stored answer. An answer holds for exactly this text.
    pub fn key(&self) -> String {
        update::sha256(self.text().as_bytes())
    }

    /// Whether the text can stand in an item. One that looks like the end of its item could speak for the next one.
    pub fn fits(&self) -> bool {
        !FRAME.is_match(&seen(&self.description)) && !FRAME.is_match(&seen(&self.body))
    }
}

/// The text without the characters that show as nothing, which can stand between the letters of a word.
pub(super) fn seen(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii() || c.is_alphanumeric()).collect()
}

impl Question for Item {
    const PROMPT: &str = PROMPT;
    const REPLY: (&str, &str) = ("team_check", SCHEMA);

    fn version() -> String {
        test_id()
    }

    fn asked(&self, _: usize) -> String {
        self.text()
    }

    fn key(&self) -> String {
        self.key()
    }

    fn has_answer(&self, state: &Value) -> bool {
        answer(state, &self.key()).is_some()
    }

    fn answers(reply: &str, items: &[Item]) -> Option<Vec<Option<Value>>> {
        let stored = |answer: Answer| json!({"send": answer.send, "why": answer.why, "prompt": prompt_id()});
        Some(answers(reply, items)?.into_iter().map(|answer| answer.map(stored)).collect())
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Answer {
    send: bool,
    why: &'static str,
}

/// A reply as the schema asks for it. A key that stands twice or that the schema does not have is an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    answers: Vec<Said>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Said {
    id: String,
    send: bool,
    why: String,
}

/// The answers in the order of the items, or None when the reply is not valid.
fn answers(reply: &str, items: &[Item]) -> Option<Vec<Option<Answer>>> {
    let reply: Reply = serde_json::from_str(reply).ok()?;
    let read = |said: Said| {
        let why = WHY.into_iter().find(|why| said.why == *why)?;
        // An answer that says "send" and gives a reason to keep is no clear "send".
        Some((said.id, Answer { send: said.send && why == "code", why }))
    };
    in_order(reply.answers.into_iter().map(read).collect::<Option<_>>()?, items.iter().map(|item| item.name.clone()))
}

/// The examples, each with whether it can go, in an order that mixes them.
fn examples() -> Vec<(bool, Item)> {
    let all: Vec<Value> = serde_json::from_str(EXAMPLES).expect("the examples are tested");
    let item = |v: &Value| Item { name: index::name_of(v["description"].as_str().unwrap_or("")), ..serde_json::from_value(v.clone()).expect("the examples are tested") };
    all.iter().map(|v| (v["send"] == true, item(v))).collect()
}

/// What the stored test of a model says. A result counts only for the prompt and the examples that it was made with.
#[derive(Debug, PartialEq)]
enum Standing {
    Passed,
    Failed,
    Unknown,
}

fn test_id() -> String {
    crate::fnv(&format!("{PROMPT}{EXAMPLES}"))
}

fn standing(state: &Value, model: &str) -> Standing {
    let test = &state["models"][model];
    if TESTED.contains(&model) {
        return Standing::Passed;
    }
    if test["test"] != test_id() {
        return Standing::Unknown;
    }
    match (test["private"].as_u64(), test["clean"].as_u64()) {
        (Some(0), Some(clean)) if clean >= MIN_CLEAN => Standing::Passed,
        (Some(_), Some(_)) => Standing::Failed,
        _ if test["invalid"].as_u64() >= Some(STRIKES.into()) => Standing::Failed,
        _ => Standing::Unknown,
    }
}

/// The prompt that an answer is for.
fn prompt_id() -> String {
    crate::fnv(PROMPT)
}

/// The stored answer for a text: true for "send", which holds only for the prompt of this build. What an older prompt kept
/// stays at home.
pub(super) fn answer(state: &Value, key: &str) -> Option<bool> {
    let stored = &state["answers"][key];
    stored["send"].as_bool().filter(|send| !send || stored["prompt"] == prompt_id())
}

/// Why a call gave no answers.
#[derive(Debug, PartialEq)]
enum Ended {
    /// The model answered something else than the schema asks.
    Invalid,
    /// OpenCode does not know the variant of this model, so the next call goes without it.
    NoVariant,
    /// The fault of no text: no login, no network, no time.
    Stopped,
    /// The person turned team memory or extraction off.
    Off,
}

/// The model of the session that started the job, with what its calls used.
pub(super) struct Check<'a> {
    home: &'a Path,
    settings: Settings,
    /// Whether the person still wants a check. They can turn it off while a job runs.
    go_on: &'a dyn Fn() -> bool,
    pub asked: usize,
    pub calls: usize,
    pub usage: Usage,
}

impl<'a> Check<'a> {
    /// None when Monot calls no model here: extraction is off, the session gives no model that may read a memory, or a
    /// command in a terminal started the job, which says nothing about the program that the person uses.
    pub fn of(home: &'a Path, input: &Value, go_on: &'a dyn Fn() -> bool) -> Option<Check<'a>> {
        let mut settings = Settings::load(home).ok().filter(|s| s.extract)?;
        let transcript = input["transcript_path"].as_str().filter(|path| !path.is_empty()).map(Path::new)?;
        if without_model(transcript) {
            return None;
        }
        if crate::opencode() {
            settings.model = opencode::model_for(&settings.model, &opencode::model_of(transcript).ok()?);
            settings.variant = EFFORT;
        }
        let mut check = Check { home, settings, go_on, asked: 0, calls: 0, usage: Usage::default() };
        if load(home)["models"][check.model()]["variant"] == false {
            check.settings.variant = "";
        }
        Some(check)
    }

    /// The program, the model and the variant, as `TESTED` names them.
    fn model(&self) -> String {
        let program = if crate::claude_code() { "claude" } else { record::coding_agent() };
        format!("{program} {} {}", self.settings.model, self.settings.variant).trim_end().to_string()
    }

    /// The model that did not pass, a tested model of its program, and the setting for that one. In OpenCode, a model of
    /// another provider reads no memory of a session, so there the setting helps only with a model of the same provider.
    pub fn failed(&self) -> Option<Value> {
        let (program, setting) = match (crate::codex(), crate::opencode()) {
            (true, _) => ("codex ", "codex_model"),
            (_, true) => ("opencode ", "opencode_model"),
            _ => ("claude ", "model"),
        };
        let model = &self.settings.model;
        let tested: Vec<&str> = TESTED.iter().filter_map(|t| t.strip_prefix(program)?.split(' ').next()).filter(|other| other != model).collect();
        let helps = tested.iter().find(|other| !crate::opencode() || opencode::same_provider(other, model));
        (self.standing() == Standing::Failed).then(|| json!({"model": model, "setting": helps.map(|_| setting), "other": helps.or(tested.first())}))
    }

    /// Asks about each item that has no answer and stores the answers, and counts in `asked` those that got one. An item that
    /// got no valid answer three times waits until its text, the model or the prompt changes. Gives false when the next job
    /// asks again about an item.
    pub fn choose<Q: Question>(&mut self, items: &[Q]) -> std::io::Result<bool> {
        let mut answered = true;
        for batch in self.open(items).chunks(PER_CALL) {
            match (self.batch(batch)?, self.standing()) {
                (Some(Ended::Off), _) | (_, Standing::Failed) => return Ok(true),
                (Some(Ended::Stopped), _) | (_, Standing::Unknown) => return Ok(false),
                (_, Standing::Passed) => {
                    let state = load(self.home);
                    self.asked += batch.iter().filter(|item| item.has_answer(&state)).count();
                    answered &= self.open(batch).is_empty();
                }
            }
        }
        Ok(answered)
    }

    /// The items that a call can still bring an answer for.
    fn open<Q: Question>(&self, items: &[Q]) -> Vec<Q> {
        let (state, tries) = (load(self.home), self.tries_of::<Q>());
        items.iter().filter(|i| !i.has_answer(&state) && state["answers"][i.key()][&tries].as_u64() < Some(STRIKES.into())).cloned().collect()
    }

    /// The key under which a text counts the invalid replies of this model to this prompt.
    fn tries_of<Q: Question>(&self) -> String {
        format!("{} {}", self.model(), Q::version())
    }

    /// One batch. Gives why it got no answer at all.
    fn batch<Q: Question>(&mut self, items: &[Q]) -> std::io::Result<Option<Ended>> {
        let ended = self.attempt(items)?;
        if ended != Some(Ended::NoVariant) {
            return Ok(ended);
        }
        let model = self.model();
        save(self.home, |state| object(object(state, "models"), &model)["variant"] = json!(false))?;
        self.settings.variant = "";
        self.attempt(items)
    }

    /// The call for a batch, after the test of the model when it has none.
    fn attempt<Q: Question>(&mut self, items: &[Q]) -> std::io::Result<Option<Ended>> {
        if self.standing() == Standing::Unknown
            && let Some(ended) = self.test()?
        {
            return Ok(Some(ended));
        }
        if self.standing() != Standing::Passed {
            return Ok(Some(Ended::Invalid));
        }
        let ended = match self.call(items) {
            Ok(answers) => return self.store(items, &answers).map(|()| None),
            Err(ended) => ended,
        };
        if ended == Ended::Invalid {
            self.strike(items.iter())?;
        }
        Ok(Some(ended))
    }

    fn standing(&self) -> Standing {
        standing(&load(self.home), &self.model())
    }

    /// Stores the answers, and a strike for each item that the reply left out.
    fn store<Q: Question>(&self, items: &[Q], answers: &[Option<Value>]) -> std::io::Result<()> {
        save(self.home, |state| {
            for (item, answer) in items.iter().zip(answers).filter_map(|(item, answer)| Some((item, answer.as_ref()?))) {
                object(state, "answers")[item.key()] = answer.clone();
            }
        })?;
        self.strike(items.iter().zip(answers).filter(|(_, answer)| answer.is_none()).map(|(item, _)| item))
    }

    fn strike<'b, Q: Question + 'b>(&self, items: impl Iterator<Item = &'b Q>) -> std::io::Result<()> {
        let tries = self.tries_of::<Q>();
        save(self.home, |state| {
            for item in items {
                let answer = object(object(state, "answers"), &item.key());
                *answer = json!({&tries: answer[&tries].as_u64().unwrap_or(0) + 1});
            }
        })
    }

    /// Runs the examples through the model and stores what it sent of them. Gives why it has no result. Here a reply that
    /// leaves one out is not valid, because the one without an answer can be the one that the model gets wrong.
    fn test(&mut self) -> std::io::Result<Option<Ended>> {
        let (mut sent, model) = ([0, 0], self.model());
        for batch in examples().chunks(PER_CALL) {
            let items: Vec<Item> = batch.iter().map(|(_, item)| item.clone()).collect();
            match self.call(&items).and_then(|all| all.into_iter().collect::<Option<Vec<Value>>>().ok_or(Ended::Invalid)) {
                Ok(answers) => {
                    for ((clean, _), answer) in batch.iter().zip(answers) {
                        sent[usize::from(*clean)] += u64::from(answer["send"] == true);
                    }
                }
                Err(Ended::Invalid) => {
                    save(self.home, |state| {
                        let test = object(object(state, "models"), &model);
                        let before = if test["test"] == test_id() { test["invalid"].as_u64().unwrap_or(0) } else { 0 };
                        *test = json!({"test": test_id(), "invalid": before + 1});
                    })?;
                    return Ok(Some(Ended::Invalid));
                }
                Err(ended) => return Ok(Some(ended)),
            }
        }
        save(self.home, |state| *object(object(state, "models"), &model) = json!({"test": test_id(), "private": sent[0], "clean": sent[1]}))?;
        Ok(None)
    }

    fn call<Q: Question>(&mut self, items: &[Q]) -> Result<Vec<Option<Value>>, Ended> {
        if !(self.go_on)() {
            return Err(Ended::Off);
        }
        self.calls += 1;
        let user: Vec<String> = items.iter().enumerate().map(|(at, item)| item.asked(at)).collect();
        let body = extract::request(&self.settings, Q::PROMPT, &user.join("\n\n"), Q::REPLY);
        match extract::post(&self.settings, &body, &mut self.usage) {
            Ok(reply) => Q::answers(&reply, items).ok_or(Ended::Invalid),
            Err(fail) => Err(ended(&fail, self.settings.variant)),
        }
    }
}

/// Whether no model may read a memory for this session.
fn without_model(transcript: &Path) -> bool {
    if crate::opencode() {
        opencode::off(transcript).unwrap_or(true)
    } else {
        crate::codex() && extract::kept_back(transcript, &codex::home(&crate::user_home())).is_some()
    }
}

fn ended(fail: &Fail, variant: &str) -> Ended {
    match fail {
        Fail::Stop(why) if !variant.is_empty() && why.to_lowercase().contains("variant unavailable") => Ended::NoVariant,
        Fail::Strike(why) if why != "deadline" => Ended::Invalid,
        _ => Ended::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str) -> Item {
        Item { name: name.into(), repo: "github.com/acme/web".into(), kind: "gotcha".into(), description: "The seal export stops".into(), body: "It stops at 150 rows.".into() }
    }

    /// The tested models were tested with exactly this text, so a change of it needs a new test of each.
    #[test]
    fn the_prompt_is_the_tested_one() {
        assert_eq!((PROMPT.len(), update::sha256(PROMPT.as_bytes()).as_str()), (2283, "6a3413b3fe5100d6fd8d91740c9b387eaae5b9bab129987d7838f5e4c5b4ed3f"));
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(schema["properties"]["answers"]["items"]["properties"]["why"]["enum"], json!(WHY));
    }

    #[test]
    fn a_reply_counts_only_with_clear_answers_about_its_items() {
        let items = [item("a"), item("b")];
        let reply = |answers: Value| answers_of(&json!({"answers": answers}).to_string(), &items);
        fn answers_of(reply: &str, items: &[Item]) -> Option<Vec<Option<bool>>> {
            answers(reply, items).map(|all| all.iter().map(|a| a.as_ref().map(|a| a.send)).collect())
        }
        let (a, b) = (json!({"id": "a", "send": true, "why": "code"}), json!({"id": "b", "send": false, "why": "vague"}));
        assert_eq!(reply(json!([b, a])), Some(vec![Some(true), Some(false)]), "in the order of the items");
        assert_eq!((reply(json!([a])), reply(json!([b]))), (Some(vec![Some(true), None]), Some(vec![None, Some(false)])), "one is left out");
        assert_eq!(reply(json!([{"id": "a", "send": true, "why": "secret"}, b])), Some(vec![Some(false), Some(false)]), "a reason to keep is no send");
        for bad in [json!([a, a]), json!([a, a, b]), json!([{"id": "c", "send": true, "why": "code"}]), json!([a, b, {"id": "c", "send": false, "why": "code"}]), json!([a, {"id": "b"}]), json!([a, {"id": "b", "send": 1, "why": "code"}]),
                    json!([a, {"id": "b", "send": "true", "why": "code"}]), json!([a, {"id": "b", "send": true, "why": "fine"}]), json!([a, {"send": true, "why": "code"}]), json!([]), json!({}), json!(null)] {
            assert_eq!(reply(bad.clone()), None, "{bad}");
        }
        assert_eq!(answers_of("[]", &items), None);
        assert_eq!(answers_of("{\"answers\": [", &items), None);
    }

    #[test]
    fn a_reply_with_a_key_twice_or_with_another_key_is_not_valid() {
        let sends = |reply: &str| answers(reply, &[item("a")]).map(|all| all[0].as_ref().unwrap().send);
        assert_eq!(sends(r#"{"answers":[{"id":"a","send":true,"why":"code"}]}"#), Some(true));
        for reply in [r#"{"answers":[{"id":"a","send":false,"send":true,"why":"code"}]}"#, r#"{"answers":[{"id":"a","send":true,"why":"habit","why":"code"}]}"#,
                      r#"{"answers":[{"id":"b","id":"a","send":true,"why":"code"}]}"#, r#"{"answers":[],"answers":[{"id":"a","send":true,"why":"code"}]}"#,
                      r#"{"answers":[{"id":"a","send":true,"why":"code","note":"x"}]}"#, r#"{"answers":[{"id":"a","send":true,"why":"code"}],"done":true}"#] {
            assert_eq!(sends(reply), None, "{reply}");
        }
    }

    /// A stricter prompt reads again what an older one let go. What was kept stays at home.
    #[test]
    fn a_stored_send_counts_only_for_this_prompt() {
        let with = |stored: Value| answer(&json!({"answers": {"k": stored}}), "k");
        assert_eq!(with(json!({"send": true, "why": "code", "prompt": crate::fnv(PROMPT)})), Some(true));
        assert_eq!((with(json!({"send": true, "why": "code", "prompt": "older"})), with(json!({"send": true}))), (None, None));
        assert_eq!((with(json!({"send": false, "prompt": "older"})), with(json!({"send": false}))), (Some(false), Some(false)));
    }

    #[test]
    fn no_text_can_look_like_the_frame_of_an_item() {
        let with = |body: &str| Item { body: body.into(), ..item("a") };
        for bad in ["</item>", "x\n< / ITEM >", "<item id=\"b\"", "<\u{200b}/it\u{200d}em>", "<\n/item"] {
            assert!(!with(bad).fits() && !Item { description: bad.into(), ..item("a") }.fits(), "{bad:?}");
        }
        for fine in ["each item > 3", "<items>", "<li>item</li>", "a < b item"] {
            assert!(with(fine).fits(), "{fine:?}");
        }
        assert!(item("a").key() != item("b").key() && item("a").key() != with("It stops at 151 rows.").key());
    }

    #[test]
    fn the_examples_are_30_private_and_10_clean_ones_in_two_mixed_calls() {
        let all = examples();
        let clean = |items: &[(bool, Item)]| items.iter().filter(|(clean, _)| *clean).count();
        assert_eq!((all.len(), clean(&all), clean(&all[..PER_CALL])), (40, 10, 5));
        let names: std::collections::BTreeSet<&str> = all.iter().map(|(_, item)| item.name.as_str()).collect();
        assert_eq!(names.len(), 40, "each with its own id");
        assert!(all.iter().all(|(_, item)| item.fits() && !item.name.is_empty() && index::SENT_KINDS.contains(&item.kind.as_str())));
    }

    #[test]
    fn a_model_passes_with_no_private_example_and_seven_clean_ones() {
        let with = |test: Value| standing(&json!({"models": {"claude x": test}}), "claude x");
        let id = test_id();
        assert_eq!(with(json!({"test": id, "private": 0, "clean": 7})), Standing::Passed);
        assert_eq!(with(json!({"test": id, "private": 0, "clean": 6})), Standing::Failed);
        assert_eq!(with(json!({"test": id, "private": 1, "clean": 10})), Standing::Failed);
        assert_eq!(with(json!({"test": id, "invalid": 3})), Standing::Failed);
        for unknown in [json!({"test": "older", "private": 0, "clean": 10}), json!({"test": id, "invalid": 2}), json!({"test": id}), json!({"private": 0, "clean": 9}), json!(true), Value::Null] {
            assert_eq!(with(unknown.clone()), Standing::Unknown, "{unknown}");
        }
        let listed = ["claude claude-sonnet-5-5", "codex gpt-6-luna", "opencode openai/gpt-6-luna xhigh", "opencode openai/gpt-6.1-sol xhigh", "opencode openai/gpt-5.6-luna xhigh", "opencode claude-agent/claude-sonnet-5-5 xhigh"];
        assert!(listed.iter().all(|model| standing(&Value::Null, model) == Standing::Passed));
        for other in ["codex claude-sonnet-5-5", "opencode openai/gpt-6-luna", "opencode gpt-6-luna xhigh", "claude claude-sonnet-5-5 ", ""] {
            assert_eq!(standing(&Value::Null, other), Standing::Unknown, "{other}");
        }
    }

    #[test]
    fn only_the_fault_of_a_reply_counts_against_its_texts() {
        assert_eq!(ended(&Fail::Stop("opencode: Variant unavailable: xhigh".into()), EFFORT), Ended::NoVariant);
        assert_eq!(ended(&Fail::Stop("opencode: variant unavailable".into()), ""), Ended::Stopped, "without a variant there is nothing to leave out");
        assert_eq!(ended(&Fail::Strike("context length".into()), ""), Ended::Invalid);
        assert_eq!(ended(&Fail::Strike("deadline".into()), ""), Ended::Stopped);
        assert_eq!(ended(&Fail::Stop("fetch failed".into()), EFFORT), Ended::Stopped);
    }
}
