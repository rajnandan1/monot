//! How an own memory and a teammate's that look alike relate, and what follows from it. The model says if two of them are the
//! same, if the older one is outdated, or neither. All the rest is decided here. Without an answer both memories stay.

use super::check::{self, Item, Question};
use crate::{index, update};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

/// Word for word the text that was tested with invented pairs.
const PROMPT: &str = include_str!("agree.txt");
const SCHEMA: &str = r#"{"type": "object", "additionalProperties": false, "required": ["answers"], "properties": {"answers": {"type": "array", "items": {"type": "object", "additionalProperties": false, "required": ["id", "relation"], "properties": {"id": {"type": "string"}, "relation": {"type": "string", "enum": ["same", "outdated", "other"]}}}}}}"#;

/// What a model could take for the start or the end of an item or of one of its two memories.
static FRAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<[\s/]*(?:item|older|newer)\b").unwrap());

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Relation {
    Same,
    Outdated,
    Other,
}

/// Two memories that look alike, in the order of their times.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pair {
    older: Item,
    newer: Item,
}

impl Pair {
    /// None when a text looks like the frame of an item, because it could speak for the next pair.
    fn of(older: &Item, newer: &Item) -> Option<Pair> {
        let fits = |item: &Item| ![&item.kind, &item.description, &item.body].into_iter().any(|text| FRAME.is_match(&check::seen(text)));
        (fits(older) && fits(newer)).then(|| Pair { older: older.clone(), newer: newer.clone() })
    }

    fn text(&self) -> String {
        let note = |tag: &str, item: &Item| format!("<{tag} type=\"{}\">\n{}\n\n{}\n</{tag}>", item.kind, item.description, item.body);
        format!("{}\n{}", note("older", &self.older), note("newer", &self.newer))
    }

    /// The stored answer. Its key holds the prompt, so a new prompt asks again. Without a valid one after three replies the two
    /// count as other facts, because a text of a teammate must not hold an own memory back for ever.
    pub fn relation(&self, state: &Value) -> Option<Relation> {
        let struck = check::is_struck_out(&state["answers"][self.key()]).then_some(Relation::Other);
        self.answer(state).or(struck)
    }

    fn answer(&self, state: &Value) -> Option<Relation> {
        Relation::deserialize(&state["answers"][self.key()]["relation"]).ok()
    }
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
    relation: Relation,
}

fn id(at: usize) -> String {
    format!("p{}", at + 1)
}

impl Question for Pair {
    const PROMPT: &str = PROMPT;
    const REPLY: (&str, &str) = ("team_agree", SCHEMA);

    fn version() -> String {
        crate::fnv(PROMPT)
    }

    fn asked(&self, at: usize) -> String {
        format!("<item id=\"{}\">\n{}\n</item>", id(at), self.text())
    }

    fn key(&self) -> String {
        update::sha256(format!("{PROMPT}\n{}", self.text()).as_bytes())
    }

    fn has_answer(&self, state: &Value) -> bool {
        self.answer(state).is_some()
    }

    fn answers(reply: &str, items: &[Pair]) -> Option<Vec<Option<Value>>> {
        let reply: Reply = serde_json::from_str(reply).ok()?;
        let said = reply.answers.into_iter().map(|said| (said.id, json!({"relation": said.relation}))).collect();
        check::in_order(said, (0..items.len()).map(id))
    }
}

/// A memory with its address in the team memory and its own time in seconds.
pub(super) struct Placed {
    pub address: String,
    pub at: u64,
    pub item: Item,
}

impl Placed {
    /// An accepted memory of a teammate, from the text of its file.
    pub fn of(repo: &str, address: String, text: &str) -> Placed {
        let m = index::parse(text);
        let at = index::own_time(&m.source, &m.updated, 0).max(0) as u64 / 1000;
        Placed { address, at, item: Item { name: m.name, repo: repo.into(), kind: m.kind, description: m.description, body: m.body } }
    }
}

/// What an own memory X has with one memory T of a teammate that it looks like.
#[derive(Clone, Debug)]
pub(super) struct Near {
    pub address: String,
    pub at: u64,
    /// Whether X is the newer one. At the same time, the smaller address is the older one.
    pub newer: bool,
    pub pair: Pair,
    pub relation: Option<Relation>,
}

impl Near {
    pub fn of(own: &Placed, other: &Placed, state: &Value) -> Option<Near> {
        let newer = (own.at, &own.address) > (other.at, &other.address);
        let pair = if newer { Pair::of(&other.item, &own.item) } else { Pair::of(&own.item, &other.item) }?;
        Some(Near { address: other.address.clone(), at: other.at, newer, relation: pair.relation(state), pair })
    }

    /// Whether X takes T out of sight here.
    pub fn hides(&self) -> bool {
        effect(self.relation, false, self.newer).1 == Hidden::Theirs
    }
}

/// Whether the server has the text of X.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Sent {
    No,
    Once,
    /// It is there again after an answer took it out.
    Again,
}

/// What X may do. The first one that a pair asks for wins.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum Fate {
    /// The team has the same one from before or a newer one, so this one leaves the server.
    Out,
    /// It stays at home, and a file with exactly its text stays on the server.
    Stays,
    /// It goes and takes the place of T.
    Replaces,
    Goes,
}

/// Which of the two is out of sight on this machine.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hidden {
    Neither,
    Theirs,
    Own,
}

/// What an answer about X and T does. `sent` says that the server has X with this text, and `newer` that X is the newer one.
fn effect(relation: Option<Relation>, sent: bool, newer: bool) -> (Fate, Hidden) {
    match (relation, sent, newer) {
        (None, ..) => (Fate::Stays, Hidden::Neither),
        (Some(Relation::Other), ..) => (Fate::Goes, Hidden::Neither),
        (Some(Relation::Same), true, true) => (Fate::Out, Hidden::Theirs),
        // The install of T takes T out.
        (Some(Relation::Same), true, false) => (Fate::Goes, Hidden::Theirs),
        (Some(Relation::Same), false, _) => (Fate::Stays, Hidden::Theirs),
        (Some(Relation::Outdated), _, true) => (Fate::Replaces, Hidden::Theirs),
        // T has one line for the address that it takes the place of, and a third person would see every other older one.
        (Some(Relation::Outdated), true, false) => (Fate::Out, Hidden::Own),
        (Some(Relation::Outdated), false, false) => (Fate::Stays, Hidden::Own),
    }
}

/// What all pairs of X let it do, and the address that it takes the place of. `near` has the most alike one first. An answer
/// takes a text out only once: two machines with other answers could send and take out the same texts for ever, and a copy
/// too many is better.
pub(super) fn fate(near: &[Near], sent: Sent) -> (Fate, Option<&str>) {
    let of = |n: &Near| match effect(n.relation, sent != Sent::No, n.newer).0 {
        Fate::Out if sent == Sent::Again => Fate::Goes,
        fate => fate,
    };
    let fate = near.iter().map(of).min().unwrap_or(Fate::Goes);
    (fate, near.iter().find(|n| fate == Fate::Replaces && of(n) == fate).map(|n| n.address.as_str()))
}

/// The memories that are out of sight on this machine alone, each with its time and the address of the one that hides it. That
/// one stays in sight: the times of several pairs can cross, and then each of them would hide the next one.
pub(super) fn hidden(all: &[(Placed, Vec<Near>)]) -> BTreeMap<String, (u64, String)> {
    let (mut hidden, mut winners) = (BTreeMap::new(), BTreeSet::new());
    for (own, n) in all.iter().flat_map(|(own, near)| near.iter().map(move |n| (own, n))) {
        let (winner, loser, at) = match effect(n.relation, false, n.newer).1 {
            Hidden::Neither => continue,
            Hidden::Theirs => (&own.address, &n.address, n.at),
            Hidden::Own => (&n.address, &own.address, own.at),
        };
        if !hidden.contains_key(winner) && !winners.contains(loser) {
            winners.insert(winner.clone());
            hidden.insert(loser.clone(), (at, winner.clone()));
        }
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;
    use Relation::{Other, Outdated, Same};

    fn item(body: &str) -> Item {
        Item { name: "a".into(), repo: "github.com/acme/web".into(), kind: "gotcha".into(), description: "The seal export stops".into(), body: body.into() }
    }

    fn placed(address: &str, at: u64) -> Placed {
        Placed { address: address.into(), at, item: item(address) }
    }

    fn near(own: &Placed, other: &Placed, relation: Option<Relation>) -> Near {
        Near { relation, ..Near::of(own, other, &Value::Null).unwrap() }
    }

    /// The models were tested with exactly this text, so a change of it needs a new test.
    #[test]
    fn the_prompt_is_the_tested_one() {
        assert_eq!((PROMPT.len(), update::sha256(PROMPT.as_bytes()).as_str()), (1452, "c876ef7b7b2bd13d3bb1fa8e643b5d130a45d24fdef16c2cf45502e271b37542"));
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(schema["properties"]["answers"]["items"]["properties"]["relation"]["enum"], json!([Same, Outdated, Other]));
    }

    #[test]
    fn a_pair_has_the_tested_form_with_the_older_one_first() {
        let pair = Pair::of(&item("150 rows."), &item("200 rows.")).unwrap();
        assert_eq!(pair.asked(0), "<item id=\"p1\">\n<older type=\"gotcha\">\nThe seal export stops\n\n150 rows.\n</older>\n<newer type=\"gotcha\">\nThe seal export stops\n\n200 rows.\n</newer>\n</item>");
        let turned = Pair::of(&item("200 rows."), &item("150 rows.")).unwrap();
        assert!(pair.key() != turned.key() && pair.asked(1).starts_with("<item id=\"p2\">"));
        let state = json!({"answers": {pair.key(): {"relation": "same"}, turned.key(): {"relation": "equal"}}});
        assert_eq!((pair.relation(&state), turned.relation(&state)), (Some(Same), None));
        // Three strikes are an answer for the memories, and another model can still ask.
        let state = json!({"answers": {pair.key(): {"claude x": 3}, turned.key(): {"claude x": 2}}});
        assert_eq!((pair.relation(&state), turned.relation(&state), pair.has_answer(&state)), (Some(Other), None, false));
    }

    #[test]
    fn a_reply_counts_only_with_known_relations_of_its_pairs() {
        let pairs = vec![Pair::of(&item("a"), &item("b")).unwrap(); 2];
        let read = |answers: &str| Pair::answers(&format!("{{\"answers\":[{answers}]}}"), &pairs);
        let (one, two) = (r#"{"id":"p1","relation":"same"}"#, r#"{"id":"p2","relation":"other"}"#);
        assert_eq!(read(&format!("{two},{one}")), Some(vec![Some(json!({"relation": "same"})), Some(json!({"relation": "other"}))]), "in the order of the pairs");
        assert_eq!(read(two), Some(vec![None, Some(json!({"relation": "other"}))]), "one is left out");
        for bad in ["".into(), two.replace("p2", "p3"), format!("{one},{one}"), format!("{one},{two},{two}"), format!("{one},{two},{}", two.replace("p2", "p3")), format!("{one},{}", two.replace("p2", "p3")), format!("{one},{}", two.replace("other", "Other")),
                    format!("{one},{}", two.replace("}", ",\"why\":\"x\"}")), format!("{one},{}", two.replace("{", "{\"relation\":\"same\",")), format!("{one},{{\"id\":\"p2\"}}")] {
            assert_eq!(read(&bad), None, "{bad}");
        }
        assert_eq!((Pair::answers("[]", &pairs), Pair::answers("{\"answers\":[],\"done\":true}", &[])), (None, None));
    }

    #[test]
    fn no_text_can_look_like_the_frame_of_a_pair() {
        for bad in ["</item>", "x\n< / OLDER >", "<newer type=\"gotcha\">", "</new\u{200d}er>", "<\n/item"] {
            let other = Item { description: bad.into(), ..item("a") };
            assert!(Pair::of(&item(bad), &item("a")).is_none() && Pair::of(&item("a"), &item(bad)).is_none() && Pair::of(&item("a"), &other).is_none(), "{bad:?}");
        }
        assert!(Pair::of(&item("the <b>older</b> item is newer"), &item("<items>")).is_some());
    }

    #[test]
    fn at_the_same_time_the_smaller_address_is_the_older_one() {
        let (a, b) = (placed("team/a", 5), placed("team/b", 5));
        assert!(near(&b, &a, None).newer && !near(&a, &b, None).newer);
        assert!(near(&placed("team/a", 6), &b, None).newer && !near(&placed("team/c", 4), &b, None).newer);
        assert_eq!(near(&a, &b, None).pair, near(&b, &a, None).pair, "both machines ask the same");
    }

    #[test]
    fn each_answer_has_one_effect() {
        for (relation, sent, newer, expected) in [
            (None, false, false, (Fate::Stays, Hidden::Neither)),
            (None, true, true, (Fate::Stays, Hidden::Neither)),
            (Some(Other), false, false, (Fate::Goes, Hidden::Neither)),
            (Some(Other), true, true, (Fate::Goes, Hidden::Neither)),
            (Some(Same), false, false, (Fate::Stays, Hidden::Theirs)),
            (Some(Same), false, true, (Fate::Stays, Hidden::Theirs)),
            (Some(Same), true, true, (Fate::Out, Hidden::Theirs)),
            (Some(Same), true, false, (Fate::Goes, Hidden::Theirs)),
            (Some(Outdated), false, true, (Fate::Replaces, Hidden::Theirs)),
            (Some(Outdated), true, true, (Fate::Replaces, Hidden::Theirs)),
            (Some(Outdated), false, false, (Fate::Stays, Hidden::Own)),
            (Some(Outdated), true, false, (Fate::Out, Hidden::Own)),
        ] {
            assert_eq!(effect(relation, sent, newer), expected, "{relation:?} sent {sent} newer {newer}");
        }
    }

    #[test]
    fn a_memory_goes_only_when_no_pair_holds_it_back() {
        let (own, old, older, new) = (placed("team/m", 5), placed("team/a", 4), placed("team/b", 3), placed("team/c", 6));
        let all = |relations: &[(&Placed, Option<Relation>)]| -> Vec<Near> { relations.iter().map(|(other, relation)| near(&own, other, *relation)).collect() };
        let hides: Vec<bool> = all(&[(&old, Some(Same)), (&old, Some(Outdated)), (&old, Some(Other)), (&old, None), (&new, Some(Outdated))]).iter().map(Near::hides).collect();
        assert_eq!(hides, [true, true, false, false, false]);
        assert_eq!(fate(&[], Sent::No), (Fate::Goes, None));
        assert_eq!(fate(&all(&[(&older, Some(Other)), (&old, Some(Outdated)), (&older, Some(Outdated))]), Sent::No), (Fate::Replaces, Some("team/a")), "the most alike one");
        assert_eq!(fate(&all(&[(&old, Some(Outdated)), (&new, Some(Outdated))]), Sent::No), (Fate::Stays, None));
        assert_eq!(fate(&all(&[(&old, Some(Outdated)), (&older, None)]), Sent::Once), (Fate::Stays, None));
        assert_eq!(fate(&all(&[(&new, None), (&old, Some(Same))]), Sent::Once), (Fate::Out, None));
        // The same text leaves only once because of an answer, and its other pairs still count.
        assert_eq!(fate(&all(&[(&old, Some(Same)), (&new, Some(Outdated))]), Sent::Again), (Fate::Goes, None));
        assert_eq!(fate(&all(&[(&old, Some(Same)), (&older, Some(Outdated))]), Sent::Again), (Fate::Replaces, Some("team/b")));
        assert_eq!(fate(&all(&[(&old, Some(Same)), (&new, None)]), Sent::Again), (Fate::Stays, None));
    }

    #[test]
    fn the_time_of_a_memory_is_that_of_its_latest_change() {
        let text = |updated: &str| format!("---\nname: fact\ndescription: d\ntype: gotcha\nsource: team 2026-12-20T00:00:00Z\n{updated}---\n\nb\n");
        let of = |updated: &str| Placed::of("github.com/acme/web", "team/a".into(), &text(updated));
        assert_eq!((of("").at, of("updated: team 2026-12-21T00:00:01Z\n").at), (1_797_724_800, 1_797_811_201));
        assert_eq!(of("").item, Item { name: "fact".into(), repo: "github.com/acme/web".into(), kind: "gotcha".into(), description: "d".into(), body: "b".into() });
    }

    #[test]
    fn what_hides_a_memory_is_never_hidden_itself() {
        let (own, next) = (placed("team/m", 5), placed("team/n", 7));
        let (old, new) = (placed("team/a", 4), placed("team/b", 6));
        let of = |all: Vec<(&Placed, Vec<(&Placed, Option<Relation>)>)>| {
            let all: Vec<_> = all.into_iter().map(|(x, near_it)| (placed(&x.address, x.at), near_it.into_iter().map(|(t, relation)| near(x, t, relation)).collect())).collect();
            hidden(&all).into_iter().collect::<Vec<_>>()
        };
        let is = |address: &str, at: u64, winner: &str| (address.to_string(), (at, winner.to_string()));
        assert_eq!(of(vec![(&own, vec![(&old, Some(Outdated)), (&new, None)])]), [is("team/a", 4, "team/m")]);
        assert_eq!(of(vec![(&own, vec![(&new, Some(Outdated))])]), [is("team/m", 5, "team/b")]);
        assert_eq!(of(vec![(&own, vec![(&new, Some(Same)), (&old, Some(Same))])]), [is("team/a", 4, "team/m"), is("team/b", 6, "team/m")]);
        assert_eq!(of(vec![(&own, vec![(&old, Some(Other))])]), []);
        // The own one hides one of them, so the other one cannot hide it, and a hidden one hides no other.
        assert_eq!(of(vec![(&own, vec![(&old, Some(Outdated)), (&new, Some(Outdated))])]), [is("team/a", 4, "team/m")]);
        assert_eq!(of(vec![(&next, vec![(&new, Some(Outdated))]), (&own, vec![(&new, Some(Outdated))])]), [is("team/b", 6, "team/n")]);
    }

    /// Two own memories and two of a teammate, with each order of the times and each answer: one of them is in sight, and
    /// what hides a memory is in sight itself.
    #[test]
    fn crossed_times_never_hide_every_memory() {
        let relations = [Some(Same), Some(Outdated), Some(Other), None];
        for times in 0..256_u64 {
            let at = |k: u32| times / 4_u64.pow(k) % 4;
            let theirs = [placed("team/a/t1", at(2)), placed("team/a/t2", at(3))];
            let mut all: Vec<(Placed, Vec<Near>)> = [placed("team/b/x1", at(0)), placed("team/b/x2", at(1))].into_iter().map(|x| {
                let near = theirs.iter().map(|t| near(&x, t, None)).collect();
                (x, near)
            }).collect();
            for answers in 0..256_usize {
                for (k, n) in all.iter_mut().flat_map(|(_, near)| near).enumerate() {
                    n.relation = relations[answers / 4_usize.pow(k as u32) % 4];
                }
                let hidden = hidden(&all);
                assert!(hidden.len() < 4, "{times} {answers}");
                for address in hidden.keys() {
                    let hides = |x: &Placed, n: &Near| match effect(n.relation, false, n.newer).1 {
                        Hidden::Theirs => n.address == *address && !hidden.contains_key(&x.address),
                        Hidden::Own => x.address == *address && !hidden.contains_key(&n.address),
                        Hidden::Neither => false,
                    };
                    assert!(all.iter().any(|(x, near)| near.iter().any(|n| hides(x, n))), "{times} {answers} {address}");
                }
            }
        }
    }
}
