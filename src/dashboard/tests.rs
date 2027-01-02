use super::overview::parts;
use super::trends::{date, level, percent_runs, short};
use super::*;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use std::io::Write;
use ui::{age, counted, fit, wrap};

const APP: &str = "github.com/acme/app";
const SHOP: &str = "github.com/acme/shop";
const HOME: &str = "/Users/dev/.monot";

fn at(time: &str) -> i64 {
    record::parse_iso(&format!("2026-12-11T{time}Z")).unwrap() as i64 * 1000
}

fn now() -> i64 {
    at("14:24:40")
}

fn hms(at: i64) -> String {
    let s = (at / 1000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn state() -> Dash {
    let mut d = Dash::new(
        HOME.into(),
        Some(APP.into()),
        "0.21.0".into(),
        now() - 60_000,
    );
    d.now = now();
    d.clock = hms(now());
    d.today = now() / DAY_MS;
    d
}

/// Reads `v` as a log line written at `when`, with times already local.
fn add_at(d: &mut Dash, when: i64, repo: &str, mut v: Value) {
    v["at"] = json!(when);
    let (started, seq) = (d.started, d.log.seq);
    d.log
        .push(when, v, now(), started, || hms(when), || when / DAY_MS);
    if !repo.is_empty() {
        let branch = if repo == APP {
            "fix-login"
        } else {
            "add-cart-api"
        };
        for e in d.log.lines.iter_mut().filter(|e| e.seq > seq) {
            (e.repo, e.branch) = (Some(repo.into()), Some(branch.into()));
        }
        for u in d.log.uses.iter_mut().filter(|u| u.seq > seq) {
            u.repo = Some(repo.into());
        }
    }
}

fn add(d: &mut Dash, time: &str, repo: &str, v: Value) {
    add_at(d, at(time), repo, v);
}

fn app(name: &str) -> String {
    format!("{APP}/{name}")
}

/// A recall line whose gate injected `injected`.
fn recall(sid: &str, ms: i64, injected: &[&str]) -> Value {
    pushed(sid, ms, injected, injected)
}

/// A recall line with `injected`, of which only `candidates` passed the gate; the rest were pushed.
fn pushed(sid: &str, ms: i64, injected: &[&str], candidates: &[&str]) -> Value {
    let candidates: Vec<Value> = candidates.iter().map(|a| json!({"address": a})).collect();
    json!({"event": "recall", "session": sid, "started_at": 1000, "ended_at": 1000 + ms,
           "injected": injected, "candidates": candidates})
}

fn deliver(sid: &str, memory: &str) -> Value {
    json!({"event": "deliver", "session": sid, "memory": memory, "chars": 798})
}

fn mcp(sid: &str, tool: &str, mut detail: Value) -> Value {
    detail["event"] = json!("mcp");
    detail["session"] = json!(sid);
    detail["tool"] = json!(tool);
    detail
}

const A: &str = "app00001-session";
const S: &str = "shop0001-session";

/// A line for a fact of an extraction, and what its memory says now.
fn fact(d: &mut Dash, time: &str, repo: &str, sid: &str, (action, name, says): (&str, &str, &str)) {
    let address = format!("{repo}/{name}");
    let line = json!({"event": "dedupe", "session": sid, "action": action, "name": name, "address": address});
    add(d, time, repo, if sid == S { coded(line) } else { line });
    d.texts.insert(address, Some(says.into()));
}

/// A daily row of a day with `yes` used memories of `judged`.
fn judged_row(yes: u64, judged: u64) -> Value {
    json!({"day": "2026-12-10", "index_size": 1, "used_signal": {"yes": yes, "judged": judged}})
}

/// A made-up day: prompts in most of the last 24 hours, then each kind of feed line.
fn busy() -> Dash {
    let mut d = state();
    let steps = app("deploy-steps");
    let port = app("test-db-port");
    let fix = app("handoffs/me--fix-login");
    let cart = format!("{SHOP}/handoffs/me--add-cart-api");
    // Hours before 14:00, then the prompts of that hour, those with a recall injection and
    // those with a pick only. Every third of these hours ends with 3 prompts with only a handoff record.
    let hours = [
        (23, 6, 2, 1),
        (22, 9, 3, 1),
        (21, 4, 1, 0),
        (20, 7, 2, 1),
        (19, 11, 4, 2),
        (18, 8, 1, 1),
        (16, 3, 1, 0),
        (14, 5, 2, 0),
        (6, 4, 1, 1),
        (5, 10, 4, 2),
        (4, 14, 5, 2),
        (3, 6, 1, 0),
        (2, 9, 3, 1),
        (1, 12, 4, 2),
    ];
    for (back, prompts, recalls, picks) in hours {
        for i in 0..prompts {
            let when = at("14:00:00") - back * HOUR_MS + i * 60_000;
            let sid = format!("hour{back:02}-{i}");
            let memory = [&steps, &port, "global/use-pnpm"][(i % 3) as usize % 3];
            let injected: &[&str] = if i < recalls { &[memory] } else { &[] };
            let ms = 20 + 9 * i + if back == 4 && i > 11 { 900 } else { back };
            add_at(&mut d, when, APP, recall(&sid, ms, injected));
            if (recalls..recalls + picks).contains(&i) {
                add_at(&mut d, when + 4000, APP, deliver(&sid, &steps));
            }
        }
        for i in 0..if back % 3 == 0 { 3 } else { 0 } {
            let when = at("14:00:00") - back * HOUR_MS + (prompts + i) * 60_000;
            let sid = format!("handoff{back:02}-{i}");
            add_at(&mut d, when, APP, pushed(&sid, 40, &[&fix], &[]));
        }
    }
    for (time, repo, sid, line) in [
        ("09:40:00", APP, A, ("new", "seed-before-e2e", "Run make seed before the browser tests, because they log in as a seeded user.")),
        ("11:20:00", SHOP, S, ("new", "stock-check-at-payment", "Stock is checked again at payment, not only when an item goes into the cart.")),
        ("11:20:00", SHOP, S, ("new", "search-index-nightly", "The search index is rebuilt each night at 02:00 UTC, so a new product can be missing until then.")),
    ] {
        fact(&mut d, time, repo, sid, line);
    }
    add(&mut d, "12:10:00", APP, mcp(A, "remember", json!({"outcome": "stored", "address": "global/short-commit-messages"})));
    d.texts.insert("global/short-commit-messages".into(), Some("Keep a commit message to one short line in the imperative.".into()));
    add(
        &mut d,
        "14:02:00",
        "",
        json!({"event": "error", "cmd": "habits", "error": "database is locked"}),
    );
    add(
        &mut d,
        "14:02:01",
        APP,
        json!({"event": "habits", "session": A, "lines": 19, "global": 3, "repo": 16}),
    );
    for memory in [
        "builtin/-home-dev-app-memory-release-process",
        &steps,
        &port,
    ] {
        add(
            &mut d,
            "14:02:01",
            APP,
            json!({"event": "hot", "session": A, "memory": memory}),
        );
    }
    add(
        &mut d,
        "14:02:03",
        APP,
        json!({"event": "pushed", "session": A, "address": fix, "how": "branch"}),
    );
    add(
        &mut d,
        "14:02:03",
        APP,
        pushed(A, 35, &[&fix, &steps], &[&steps]),
    );
    add(
        &mut d,
        "14:02:06",
        APP,
        json!({"event": "pick_drop", "session": A, "memory": port, "reason": "no_tool_call"}),
    );
    add(
        &mut d,
        "14:03:20",
        APP,
        json!({"event": "rule", "session": A, "memories": [app("no-force-push")], "entries": ["run:git push"]}),
    );
    add(&mut d, "14:04:40", SHOP, coded(recall(S, 30, &[])));
    add(
        &mut d,
        "14:05:12",
        SHOP,
        coded(mcp(S, "history", json!({"mode": "search", "hits": 8}))),
    );
    add(&mut d, "14:06:00", APP, recall(A, 28, &[]));
    add(&mut d, "14:06:30", APP, deliver(A, &steps));
    for line in [
        ("new", "login-cookie-lax", "The login cookie is SameSite=Lax, because the payment page returns with a cross-site redirect."),
        ("new", "rate-limit-in-proxy", "The rate limit of /login is in the proxy config, not in the app."),
        ("new", "session-ttl-30-days", "A session lives 30 days and is renewed on each visit."),
        ("replace", "test-db-port", "The test database listens on port 5433, so it can run beside a local Postgres."),
    ] {
        fact(&mut d, "14:08:20", APP, A, line);
    }
    add(
        &mut d,
        "14:08:20",
        APP,
        json!({"event": "extract", "session": A, "to": 9, "proposed": 7, "new": 3,
               "replaced": 1, "skipped": 3, "ms": 68_800, "cost": 0.0}),
    );
    for _ in 0..2 {
        add(
            &mut d,
            "14:09:02",
            APP,
            json!({"event": "redacted", "session": A, "rule": "generic-api-key", "section": "extract"}),
        );
    }
    add(
        &mut d,
        "14:11:58",
        "",
        json!({"event": "extract", "stop": "new binary"}),
    );
    add(&mut d, "14:12:10", SHOP, coded(recall(S, 22, &[])));
    add(&mut d, "14:13:40", SHOP, coded(pushed(S, 25, &[&cart], &[])));
    add(&mut d, "14:15:00", APP, recall(A, 31, &[]));
    for line in [
        ("new", "cart-merge-on-login", "A guest cart is merged into the account cart at login, and the newer quantity wins."),
        ("replace", "prices-in-cents", "The cart API sends prices as integer cents, and only the page formats them."),
    ] {
        fact(&mut d, "14:15:31", SHOP, S, line);
    }
    add(
        &mut d,
        "14:15:31",
        SHOP,
        coded(json!({"event": "extract", "session": S, "to": 9, "proposed": 3, "new": 1,
               "replaced": 1, "skipped": 1, "ms": 57_800})),
    );
    add(
        &mut d,
        "14:18:09",
        "",
        json!({"event": "update", "step": "binary", "result": "updated",
               "from": "0.20.0", "to": "0.21.0"}),
    );
    add(
        &mut d,
        "14:19:44",
        SHOP,
        json!({"event": "pushed", "session": S, "address": cart, "how": "branch"}),
    );
    add(
        &mut d,
        "14:19:44",
        SHOP,
        coded(pushed(S, 41, &[&cart, "global/use-pnpm"], &["global/use-pnpm"])),
    );
    add(
        &mut d,
        "14:21:10",
        APP,
        mcp(A, "recall", json!({"address": steps})),
    );
    add(&mut d, "14:22:30", APP, recall(A, 37, &[]));
    for (address, says) in [
        (steps.as_str(), "Deploy with make release, and only from main, because the tag starts the build."),
        ("global/use-pnpm", "Use pnpm, never npm or yarn."),
        (&fix, "where the work on this branch stopped"),
        (&cart, "where the work on this branch stopped"),
    ] {
        d.texts.insert(address.into(), Some(says.into()));
    }
    d.daily.rows = vec![(d.today - 1, judged_row(183, 310))];
    d.failed = 3;
    d
}

fn draw_in(d: &mut Dash, width: u16, height: u16) -> Terminal<TestBackend> {
    d.size = (width, height);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| draw(f, d)).unwrap();
    terminal
}

fn rows(d: &mut Dash, width: u16, height: u16) -> Vec<String> {
    let terminal = draw_in(d, width, height);
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| {
            (0..width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect()
}

fn screen(d: &mut Dash, width: u16, height: u16) -> String {
    rows(d, width, height).join("\n")
}

fn press(d: &mut Dash, code: KeyCode) -> bool {
    d.key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn on(tab: Tab) -> Dash {
    let mut d = busy();
    d.tab = tab;
    d
}

/// A made-up month: prompts in the log with one day without any, and a daily stats row per day.
fn month() -> Dash {
    let mut d = state();
    d.tab = Tab::Trends;
    let mut daily = String::new();
    for i in 0..30u64 {
        let when = now() - (29 - i as i64) * DAY_MS;
        let prompts = if i == 11 { 0 } else { 6 + (i * 7) % 9 };
        for p in 0..prompts {
            let injected: &[&str] = if p < 1 + (i * 3) % 5 { &["m/a"] } else { &[] };
            let sid = format!("day{i:02}-{p}");
            add_at(
                &mut d,
                when + p as i64 * 1000,
                "",
                recall(&sid, 20, injected),
            );
        }
        let row = json!({"day": &record::iso((when / 1000) as u64)[..10], "index_size": 120 + i * 9,
            "used_signal": {"yes": 2 + i % 4, "judged": 6}, "extraction_cost": 0.02, "pick_cost": 0.01,
            "model_tokens": {"extraction": {"input": 90_000 + i * 4000, "output": 9000}, "picks": {"input": 20_000 + (i * 7) % 9 * 3000, "output": 400}},
            "facts": {"new": 3 + i % 6, "replaced": 1 + i % 3, "reconciled": i % 2, "skipped": (i * 5) % 4}});
        daily += &format!("{row}\n");
    }
    d.daily = Daily::parse(daily.as_bytes());
    d
}

const OVERVIEW: [&str; 36] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends                                   all repos · newest log line 2 min ago",
    "╭ prompts that got a memory · last 24 h ────────────────────────────────────────────────────────────── 64 of 128 · 50% ╮",
    "│  ████████████████████████████████▓▓▓▓▓▓▓▓▓▓▓▓▓▒▒▒▒▒▒▒▒▒▒▒▒░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░  │",
    "│  █ by recall 36  ▓ by pick only 15  ▒ handoff record 13  ░ no memory 64                                              │",
    "│  by coding agent:  Claude Code 62 of 124  Codex 2 of 4                                                               │",
    "│  useful rate 59%  the assistant used 183 of the 310 memories that Monot judged in 30 days                            │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    "╭ learned · last 24 h ──────────────────────────────────────────────────────────────────────────────────── 10 memories ╮",
    "│ 14:15  shop         changed: The cart API sends prices as integer cents, and only the page formats them.             │",
    "│ 14:15  shop         A guest cart is merged into the account cart at login, and the newer quantity wins.              │",
    "│ 14:08  app          changed: The test database listens on port 5433, so it can run beside a local Postgres.          │",
    "│ 14:08  app          A session lives 30 days and is renewed on each visit.                                            │",
    "│ 14:08  app          The rate limit of /login is in the proxy config, not in the app.                                 │",
    "│ 14:08  app          The login cookie is SameSite=Lax, because the payment page returns with a cross-site redirect.   │",
    "│ 12:10  all repos    Keep a commit message to one short line in the imperative.                                       │",
    "│ 11:20  shop         The search index is rebuilt each night at 02:00 UTC, so a new product can be missing until then. │",
    "│ 11:20  shop         Stock is checked again at payment, not only when an item goes into the cart.                     │",
    "│ 09:40  app          Run make seed before the browser tests, because they log in as a seeded user.                    │",
    "│                                                                                                                      │",
    "│                                                                                                                      │",
    "│                                                                                                                      │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    "╭ most used memories · 7 days ─────────────────────────────────────────────────────────────────────────────────────────╮",
    "│  34  deploy-steps: Deploy with make release, and only from main, because the tag starts the build.                   │",
    "│  13  fix-login: where the work on this branch stopped                                                                │",
    "│  10  test-db-port: The test database listens on port 5433, so it can run beside a local Postgres.                    │",
    "│   7  use-pnpm: Use pnpm, never npm or yarn.                                                                          │",
    "│   2  add-cart-api: where the work on this branch stopped                                                             │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    "╭ health ──────────────────────────────────────────────────────────────────────────────────────────────────────────────╮",
    "│ ● errors     warning 1 in 24 h · newest habits 22 min ago: database is locked                                        │",
    "│ ● extraction fine    0 due · 0 failed in 24 h, 3 in all · stopped 12 min ago: new binary                             │",
    "│ ● updates    fine    binary 0.21.0                                                                                   │",
    "│ ● recall     fine    on · last added a memory 4 min ago                                                              │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    " q quit  tab next  r this repo  1 2 3 jump",
];

const OVERVIEW_SMALL: [&str; 24] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends    all repos · newest 2 min ago",
    "╭ prompts that got a memory · last 24 h ────────────────────── 64 of 128 · 50% ╮",
    "│  █████████████████████▓▓▓▓▓▓▓▓▒▒▒▒▒▒▒▒░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░  │",
    "│  █ by recall 36  ▓ by pick only 15  ▒ handoff record 13  ░ no memory 64      │",
    "│  by coding agent:  Claude Code 62 of 124  Codex 2 of 4                       │",
    "│  useful rate 59%  183 of 310 judged memories used in 30 days                 │",
    "╰──────────────────────────────────────────────────────────────────────────────╯",
    "╭ learned · last 24 h ──────────────────────────────────────────── 10 memories ╮",
    "│ 14:15  shop         changed: The cart API sends prices as integer cents, an… │",
    "│ 14:15  shop         A guest cart is merged into the account cart at login, … │",
    "│ 14:08  app          changed: The test database listens on port 5433, so it … │",
    "│ … 7 more in the Live feed                                                    │",
    "╰──────────────────────────────────────────────────────────────────────────────╯",
    "╭ most used memories · 7 days ─────────────────────────────────────────────────╮",
    "│  34  deploy-steps: Deploy with make release, and only from main, because th… │",
    "│  13  fix-login: where the work on this branch stopped                        │",
    "│  10  test-db-port: The test database listens on port 5433, so it can run be… │",
    "╰──────────────────────────────────────────────────────────────────────────────╯",
    "╭ health ──────────────────────────────────────────────────────────────────────╮",
    "│ ● errors     warning 1 in 24 h · newest habits 22 min ago: database is       │",
    "│   locked                                                                     │",
    "│ ● extraction, updates, recall fine                                           │",
    "╰──────────────────────────────────────────────────────────────────────────────╯",
    " q quit  tab next  r this repo  1 2 3 jump",
];

const OVERVIEW_FLOOR: [&str; 21] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends             all repos",
    "╭ prompts that got a memory · last 24 h ──────────── 64 of 128 · 50% ╮",
    "│  ██████████████████▓▓▓▓▓▓▓▓▒▒▒▒▒▒░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░░  │",
    "│  █ by recall 36  ▓ by pick only 15  ▒ handoff record 13            │",
    "│  ░ no memory 64                                                    │",
    "│  by coding agent:  Claude Code 62 of 124  Codex 2 of 4             │",
    "│  useful rate 59%  183 of 310 judged memories used in 30 days       │",
    "╰────────────────────────────────────────────────────────────────────╯",
    "╭ learned · last 24 h ────────────────────────────────── 10 memories ╮",
    "│ 14:15  shop         changed: The cart API sends prices as integer… │",
    "│ 14:15  shop         A guest cart is merged into the account cart … │",
    "│ 14:08  app          changed: The test database listens on port 54… │",
    "│ 14:08  app          A session lives 30 days and is renewed on eac… │",
    "│ … 6 more in the Live feed                                          │",
    "╰────────────────────────────────────────────────────────────────────╯",
    "╭ health ────────────────────────────────────────────────────────────╮",
    "│ ● errors     warning 1 in 24 h · newest habits 22 min ago:         │",
    "│   database is locked                                               │",
    "│ ● extraction, updates, recall fine                                 │",
    "╰────────────────────────────────────────────────────────────────────╯",
    " q quit  tab next  r this repo  1 2 3 jump",
];

const LIVE: [&str; 36] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends                                   all repos · newest log line 2 min ago",
    "╭ prompts per minute · last hour ────────────────────────────────────────────────────────────── 8 prompts · peak 1/min ╮",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "╰ 60 min ago ───────────────────────────────────────────────────────────────────────────────────────────────────── now ╯",
    "╭ what Monot did · 24 h ──────────────────────────────────────────────────────────────────── ● recall ● handoff ● pick ╮",
    "│ 14:02  -            -            error   habits: database is locked                                                  │",
    "│ 14:02  app          Claude Code  habits  19 lines (3 global, 16 repo)                                                │",
    "│ 14:02  app          Claude Code  hot     3 memories: -home-dev-app-memory-release-process, deploy-steps, test-db-po… │",
    "│ 14:02  app          Claude Code  memory  recall deploy-steps   handoff fix-login                                     │",
    "│ 14:02  app          Claude Code  pick    dropped test-db-port: no tool call                                          │",
    "│ 14:03  app          Claude Code  rule    shown no-force-push · run:git push                                          │",
    "│        · 1 prompt, no memory needed                                                                                  │",
    "│ 14:05  shop         Codex        tool    history search · 8 hits                                                     │",
    "│ 14:06  app          Claude Code  memory  pick deploy-steps                                                           │",
    "│ 14:08  app          Claude Code  learned The login cookie is SameSite=Lax, because the payment page returns with a … │",
    "│ 14:08  app          Claude Code  learned The rate limit of /login is in the proxy config, not in the app.            │",
    "│ 14:08  app          Claude Code  learned A session lives 30 days and is renewed on each visit.                       │",
    "│ 14:08  app          Claude Code  changed The test database listens on port 5433, so it can run beside a local Postg… │",
    "│ 14:08  app          Claude Code  extract 7 facts: 3 new, 1 replaced, 3 skipped · 68.8 s                              │",
    "│ 14:09  app          Claude Code  secret  2 redacted (generic-api-key) in extract                                     │",
    "│ 14:11  -            -            extract stopped: new binary                                                         │",
    "│        · 1 prompt, no memory needed                                                                                  │",
    "│ 14:13  shop         Codex        memory  handoff add-cart-api                                                        │",
    "│        · 1 prompt, no memory needed                                                                                  │",
    "│ 14:15  shop         Codex        learned A guest cart is merged into the account cart at login, and the newer quant… │",
    "│ 14:15  shop         Codex        changed The cart API sends prices as integer cents, and only the page formats them. │",
    "│ 14:15  shop         Codex        extract 3 facts: 1 new, 1 replaced, 1 skipped · 57.8 s                              │",
    "│ 14:18  -            -            update  binary 0.20.0 to 0.21.0                                                     │",
    "│ 14:19  shop         Codex        memory  recall use-pnpm   handoff add-cart-api                                      │",
    "│ 14:21  app          Claude Code  tool    recall deploy-steps                                                         │",
    "│        · 1 prompt, no memory needed                                                                                  │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    " q quit  tab next  e quiet  r this repo  / filter  space pause  ↑↓ scroll  end follow  1 2 3 jump",
];

const LIVE_UNFOLDED: [&str; 36] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends                                   all repos · newest log line 2 min ago",
    "╭ prompts per minute · last hour ────────────────────────────────────────────────────────────── 8 prompts · peak 1/min ╮",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "│                                                                         ██  ██  ██         ████  ██        ██  ██    │",
    "╰ 60 min ago ───────────────────────────────────────────────────────────────────────────────────────────────────── now ╯",
    "╭ what Monot did · 24 h ──────────────────────────────────────────────────────────────────── ● recall ● handoff ● pick ╮",
    "│ 14:02  -            -            error   habits: database is locked                                                  │",
    "│ 14:02  app          Claude Code  habits  19 lines (3 global, 16 repo)                                                │",
    "│ 14:02  app          Claude Code  hot     3 memories: -home-dev-app-memory-release-process, deploy-steps, test-db-po… │",
    "│ 14:02  app          Claude Code  memory  recall deploy-steps   handoff fix-login                                     │",
    "│ 14:02  app          Claude Code  pick    dropped test-db-port: no tool call                                          │",
    "│ 14:03  app          Claude Code  rule    shown no-force-push · run:git push                                          │",
    "│ 14:04  shop         Codex        recall  30 ms · nothing injected                                                    │",
    "│ 14:05  shop         Codex        tool    history search · 8 hits                                                     │",
    "│ 14:06  app          Claude Code  memory  pick deploy-steps                                                           │",
    "│ 14:08  app          Claude Code  learned The login cookie is SameSite=Lax, because the payment page returns with a … │",
    "│ 14:08  app          Claude Code  learned The rate limit of /login is in the proxy config, not in the app.            │",
    "│ 14:08  app          Claude Code  learned A session lives 30 days and is renewed on each visit.                       │",
    "│ 14:08  app          Claude Code  changed The test database listens on port 5433, so it can run beside a local Postg… │",
    "│ 14:08  app          Claude Code  extract 7 facts: 3 new, 1 replaced, 3 skipped · 68.8 s                              │",
    "│ 14:09  app          Claude Code  secret  2 redacted (generic-api-key) in extract                                     │",
    "│ 14:11  -            -            extract stopped: new binary                                                         │",
    "│ 14:12  shop         Codex        recall  22 ms · nothing injected                                                    │",
    "│ 14:13  shop         Codex        memory  handoff add-cart-api                                                        │",
    "│ 14:15  app          Claude Code  recall  31 ms · nothing injected                                                    │",
    "│ 14:15  shop         Codex        learned A guest cart is merged into the account cart at login, and the newer quant… │",
    "│ 14:15  shop         Codex        changed The cart API sends prices as integer cents, and only the page formats them. │",
    "│ 14:15  shop         Codex        extract 3 facts: 1 new, 1 replaced, 1 skipped · 57.8 s                              │",
    "│ 14:18  -            -            update  binary 0.20.0 to 0.21.0                                                     │",
    "│ 14:19  shop         Codex        memory  recall use-pnpm   handoff add-cart-api                                      │",
    "│ 14:21  app          Claude Code  tool    recall deploy-steps                                                         │",
    "│ 14:22  app          Claude Code  recall  37 ms · nothing injected                                                    │",
    "╰──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────╯",
    " q quit  tab next  e fold  r this repo  / filter  space pause  ↑↓ scroll  end follow  1 2 3 jump",
];

const LIVE_FLOOR: [&str; 9] = [
    " ◆ monot  Overview │ Live feed │ Trends",
    "╭ what Monot did · 24 h ───────────────╮",
    "│ 14:15  shop   extract 3 facts: 1 ne… │",
    "│ 14:18  -      update  to 0.21.0      │",
    "│ 14:19  shop   memory  recall use-pn… │",
    "│ 14:21  app    tool    recall deploy… │",
    "│        · 1 prompt, no memory needed  │",
    "╰─────────── ● recall ● handoff ● pick ╯",
    " q quit tab next e quiet r this repo …",
];

const TRENDS: [&str; 36] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends                                     all repos · newest log line 0 s ago",
    "╭ prompts that got a memory · 30 days · 86 of 289 · 29% ─────────────────╮╭ share by day ──────────────────────────────╮",
    "│100% │                                                                  ││                                            │",
    "│     │                                        ⢰⡀                        ││                                            │",
    "│     │                             ⡰⡀         ⡇⢇                        ││    November 2026         December 2026     │",
    "│     │       ⣄         ⢠⠓⠤⡀       ⢠⠃⢇        ⢸ ⠸⡀                       ││ Su Mo Tu We Th Fr Sa  Su Mo Tu We Th Fr Sa │",
    "│50   │      ⡜ ⠑⡄       ⡎  ⠘⡄      ⡎ ⠸⡀    ⡀  ⡎  ⢇    ⡰⢄         ⡜⠢⡀  ⡀  ││  1  2  3  4  5  6  7         1  2  3  4  5 │",
    "│     │  ⡠⣀ ⡜   ⠘⡄  ⡰⢄⡀⢰⠁   ⢱     ⡸   ⢇   ⡰⠉⠒⢴⠁  ⠸⡀  ⡰⠁⠈⠢⠔⠊⠑⠢⡀  ⢰⠁ ⠈⠒⠉⠈⠒⢄││  8  9 10 11 12 13 14   6  7  8  9 10 11 12 │",
    "│     │⠔⠉  ⠙     ⠘⡄⡰⠁ ⠈⠃    ⠈⡆    ⠁   ⠈⠢⡀⢠⠃       ⠑⢄⡰⠁       ⠈⠢⣀⠇        ││ 15 16 17 18 19 20 21  13 14 15 16 17 18 19 │",
    "│0    │           ⠘⠁         ⠘          ⠈⠃          ⠁          ⠈         ││ 22 23 24 25 26 27 28  20 21 22 23 24 25 26 │",
    "│     └──────────────────────────────────────────────────────────────────││ 29 30                 27 28 29 30 31       │",
    "│12 Nov                              26 Nov                        11 Dec││                                            │",
    "╰────────────────────────────────────────────────────────────────────────╯╰────────  <25  25-49  50-74  75%+  ─────────╯",
    "╭ useful rate ──────────────────────────────── 57% overall ╮╭ memory count ───────────────────────────── 381 on 11 Dec ╮",
    "│100% │                                                    ││400  │                                               ⢀⣀⣀⣀⣤│",
    "│     │    ⢀⢴     ⢀⢴      ⡴⡀     ⡴⡀     ⡴⡀     ⡠⡆     ⡠⡆   ││     │                                      ⢀⣀⣀⣀⣤⣤⣶⣾⣿⣿⣿⣿⣿⣿│",
    "│     │   ⡔⠁ ⡇   ⡔⠁ ⡇   ⡠⠊ ⢣   ⡠⠊ ⢣   ⡠⠊ ⢣   ⢠⠊ ⢸   ⢠⠊ ⢸   ││     │                             ⢀⣀⣀⣀⣤⣤⣶⣶⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿│",
    "│50   │ ⢀⠜   ⢸ ⢀⠜   ⢸ ⢀⠔⠁  ⠘⡄⢀⠔⠁  ⠘⡄⢀⠔⠁  ⠘⡄ ⡠⠃   ⡇ ⡠⠃   ⡇ ⡠││250  │                     ⣀⣀⣀⣠⣤⣶⣶⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿│",
    "│     │⠔⠁     ⠗⠁     ⠗⠁     ⠱⠊     ⠱⠊     ⠱⠊     ⠸⠊     ⠸⠊ ││     │             ⢀⣀⣠⣤⣴⣶⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿│",
    "│     │                                                    ││     │     ⣀⣠⣤⣴⣶⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿│",
    "│0    │                                                    ││100  │⣶⣾⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿⣿│",
    "│     └────────────────────────────────────────────────────││     └────────────────────────────────────────────────────│",
    "│12 Nov                       26 Nov                 11 Dec││12 Nov                       26 Nov                 11 Dec│",
    "╰──────────────────────────────────────────────────────────╯╰──────────────────────────────────────────────────────────╯",
    "╭ facts extracted per day ─────────────────────────────────╮╭ Monot's own model tokens · 5.7M · 0.90 USD ──────────────╮",
    "│   20                                                     ││ 400k                                                     │",
    "│                                                          ││                                                          │",
    "│              ▄          █         ▄         █          ▄ ││                                                      ▄ ▄ │",
    "│           ▄  ▀        ▄ ▀      ▄  ▀        ▄▀      ▄   ▀ ││                                      ▄ ▄ ▄ ▄█ █ █ ▀▀ ▀ ▀ │",
    "│       ▄ ▀ ▀█ ▀   █▄ ▀ █ ▀  ▄ ▀ ▀█ ▀  █ ▄ ▀ █▀   ▄ ▀▀ █ ▀ ││              ▄ ▄ ▄▄ ▄ █ ██ ▄ ▀ ▀▀ ▀ ▀▀ █ █ ██ █ █ ██ █ █ │",
    "│       ▀ █ ▀█ █ ▄ ▀█ ▀ █ █  ▀ █ ▀█ █ ▄▀ █ ▀ ██   ▀ █▀ █ █ ││      ▄▀ ▀ ▀▀ ▀ ▀ ██ █ █ ██ █ █ ██ █ ██ █ █ ██ █ █ ██ █ █ │",
    "│      ▀█ █ ██ █ ▀ ██ █ █ █▀ █ █ ██ █ ▀█ █ █ ██ ▀ █ ██ █ █ ││      ██ █ ██ █ █ ██ █ █ ██ █ █ ██ █ ██ █ █ ██ █ █ ██ █ █ │",
    "│    0 ██ █ ██ █ █ ██ █ █ ██ █ █ ██ █ ██ █ █ ██ █ █ ██ █ █ ││    0 ██ █ ██ █ █ ██ █ █ ██ █ █ ██ █ ██ █ █ ██ █ █ ██ █ █ │",
    "│      12 Nov                                        11 Dec││      12 Nov                                        11 Dec│",
    "╰───────────────── ● new ● replaced ● reconciled ● skipped ╯╰──────────────────────────────────── ● extraction ● picks ╯",
    " q quit  tab next  1 2 3 jump",
];

const TRENDS_FLOOR: [&str; 18] = [
    " ◆ monot 0.21.0   Overview │ Live feed │ Trends   all repos",
    "╭ prompts that got a memory · 30 days · 86 of 289 · 29% ───╮",
    "│100% │     ⢀⡀       ⣀⡀      ⢀⢄       ⡠⢢                   │",
    "│50   │⠤⠔⠒⠤⠒⠁⠈⠑⠢⡠⠔⠒⠤⠊ ⠈⠑⠢⡀  ⠐⠁ ⠑⠤⠤⠔⠊⠑⠊  ⠑⠒⠤⠔⠊⠑⠒⠒⠒⠒⠒⠤⠒⠉⠑⠒⠉⠉⠒│",
    "│     └────────────────────────────────────────────────────│",
    "│12 Nov                       26 Nov                 11 Dec│",
    "╰──────────────────────────────────────────────────────────╯",
    "╭ useful rate ── 57% overall ╮╭ memory count 381 on 11 Dec ╮",
    "│100% │⠤⠔⠒⠤⠔⠒⠤⠔⠒⠤⠔⠒⠤⠔⠒⠤⠔⠒⠤⠔⠒⠤││400  │⣀⣀⣀⣤⣤⣤⣤⣤⣤⣤⣤⣶⣶⣶⣶⣶⣶⣶⣶⣾⣿⣿│",
    "│     └──────────────────────││     └──────────────────────│",
    "│12 Nov        26 Nov  11 Dec││12 Nov        26 Nov  11 Dec│",
    "╰────────────────────────────╯╰────────────────────────────╯",
    "╭ facts extracted per day ─────────────────────────────────╮",
    "│   20      ▄  ▄        ▄ ▄      ▄  ▄        ▄▄      ▄   ▄ │",
    "│    0 ▄▀ ▀ ██ █ ▀ ▀▀ █ █ █▄ ▀ ▀ ██ █ ▀▀ ▀ █ ██ ▄ ▀ ▀█ █ █ │",
    "│      12 Nov                                        11 Dec│",
    "╰───────────────── ● new ● replaced ● reconciled ● skipped ╯",
    " q quit  tab next  1 2 3 jump",
];

#[test]
fn the_overview_at_120x36() {
    assert_eq!(rows(&mut on(Tab::Overview), 120, 36), OVERVIEW);
}

#[test]
fn the_overview_at_80x24() {
    assert_eq!(rows(&mut on(Tab::Overview), 80, 24), OVERVIEW_SMALL);
}

#[test]
fn the_live_feed_at_120x36_folds_prompts_without_a_memory() {
    let mut d = on(Tab::Live);
    assert_eq!(
        rows(&mut d, 80, 24)[23],
        " q quit tab next e quiet r this repo / filter space pause ↑↓ scroll end follow …"
    );
    assert_eq!(rows(&mut d, 120, 36), LIVE);
    assert!(!press(&mut d, KeyCode::Char('e')));
    assert_eq!(rows(&mut d, 120, 36), LIVE_UNFOLDED);
    press(&mut d, KeyCode::Char('e'));
    assert_eq!(rows(&mut d, 120, 36), LIVE);
}

#[test]
fn trends_at_120x36() {
    assert_eq!(rows(&mut month(), 120, 36), TRENDS);
}

#[test]
fn a_share_maps_to_one_of_four_levels() {
    assert_eq!(level((0, 0)), None);
    let percents = [0, 24, 25, 49, 50, 74, 75, 100];
    assert_eq!(
        percents.map(|p| level((100, p)).unwrap()),
        [1, 1, 2, 2, 3, 3, 4, 4]
    );
}

#[test]
fn a_day_number_is_a_date() {
    assert_eq!(date(0).to_string(), "1970-01-01");
    assert_eq!(date(19782).to_string(), "2024-02-29");
}

/// The Trends tab on a made-up day, `YYYY-MM-DD`.
fn trends_on(day: &str) -> Dash {
    let mut d = state();
    d.tab = Tab::Trends;
    d.today = day_number(day).unwrap();
    d
}

/// Where each month of the calendar starts: the columns of its `Su`, and the weekday row.
fn weekdays(rows: &[String]) -> (Vec<u16>, u16) {
    let y = rows.iter().position(|r| r.contains("Su Mo")).unwrap();
    let xs = rows[y]
        .match_indices("Su Mo")
        .map(|(i, _)| rows[y][..i].chars().count() as u16)
        .collect();
    (xs, y as u16)
}

#[test]
fn the_calendar_colours_each_day_by_its_share() {
    let mut d = trends_on("2026-12-03");
    d.log.days.insert(d.today - 13, (4, 3));
    d.log.days.insert(d.today, (4, 1));
    let got = rows(&mut d, 120, 36);
    let text = got.join("\n");
    assert!(text.contains("November 2026") && text.contains("December 2026"));
    assert!(text.contains(" <25  25-49  50-74  75%+ "), "{text}");
    let (months, top) = weekdays(&got);
    let terminal = draw_in(&mut d, 120, 36);
    let buffer = terminal.backend().buffer();
    // 20 Nov 2026 is the Friday of the third week, 3 Dec the Thursday of the first.
    let high = &buffer[(months[0] + 5 * 3, top + 3)];
    assert_eq!((high.symbol(), high.bg), ("2", Color::Rgb(230, 255, 117)));
    let today = &buffer[(months[1] + 4 * 3 + 1, top + 1)];
    assert_eq!((today.symbol(), today.bg), ("3", Color::Rgb(80, 92, 44)));
    assert!(
        today
            .modifier
            .contains(Modifier::BOLD | Modifier::UNDERLINED)
    );
    // A day with no prompt, and a day before the window, stay dim.
    for x in [months[0] + 4 * 3, months[0]] {
        let cell = &buffer[(x + 1, top + 1)];
        assert_eq!((cell.fg, cell.bg), (ui::DIM, Color::Reset));
    }
}

#[test]
fn without_colour_only_the_top_level_and_today_are_bold() {
    let mut d = trends_on("2026-12-03");
    d.color = false;
    d.log.days.insert(d.today - 13, (4, 3));
    d.log.days.insert(d.today - 12, (4, 2));
    let (months, top) = weekdays(&rows(&mut d, 120, 36));
    let terminal = draw_in(&mut d, 120, 36);
    let buffer = terminal.backend().buffer();
    let bold = |x: u16, y: u16| buffer[(x, y)].modifier.contains(Modifier::BOLD);
    assert!(bold(months[0] + 5 * 3, top + 3));
    assert!(!bold(months[0] + 6 * 3, top + 3));
}

#[test]
fn the_calendar_needs_a_trends_area_of_100_by_30() {
    // August 2026 has six week rows, the most a month can have.
    let mut d = trends_on("2026-08-15");
    let got = screen(&mut d, 100, 32);
    assert!(got.contains("30 31"), "{got}");
    assert!(got.contains("75%+"), "{got}");
    for (width, height) in [(99, 32), (100, 31), (80, 24), (60, 18)] {
        let got = screen(&mut d, width, height);
        assert!(!got.contains("Su Mo"), "{width}x{height}\n{got}");
    }
}

#[test]
fn beside_the_calendar_the_chart_title_keeps_its_percent() {
    let mut d = trends_on("2026-12-03");
    d.log.days.insert(d.today, (2000, 1000));
    let got = screen(&mut d, 100, 32);
    assert!(got.contains("a memory · 1000 of 2000 · 50% "), "{got}");
    d.log.days.insert(d.today, (1_000_000, 1_000_000));
    let got = screen(&mut d, 100, 32);
    assert!(got.contains("╭ 1000000 of 1000000 · 100% ─"), "{got}");
}

#[test]
fn each_tab_draws_at_its_smallest_size() {
    assert_eq!(rows(&mut on(Tab::Overview), 70, 21), OVERVIEW_FLOOR);
    assert_eq!(rows(&mut on(Tab::Live), 40, 9), LIVE_FLOOR);
    assert_eq!(rows(&mut month(), 60, 18), TRENDS_FLOOR);
}

#[test]
fn each_tab_says_its_smallest_size_below_it() {
    for (tab, width, height) in [
        (Tab::Overview, 69, 21),
        (Tab::Overview, 70, 20),
        (Tab::Live, 39, 9),
        (Tab::Live, 40, 8),
        (Tab::Trends, 59, 18),
        (Tab::Trends, 60, 17),
    ] {
        let (min_width, min_height) = tab.floor();
        let got = rows(&mut on(tab), width, height);
        let want = format!(
            "Make the terminal at least {min_width} by {min_height} to see the {}; it is {width} by {height} now. Tab goes to the next tab, q quits.",
            tab.name().to_lowercase()
        );
        let text: Vec<&str> = got.iter().flat_map(|r| r.split_whitespace()).collect();
        assert_eq!(text.join(" "), want);
    }
}

/// Prompts and prompts that got a memory on 2026-12-11, then the Overview's counts by recall, by
/// pick only, as a handoff record and with no memory.
fn reached(lines: &[(i64, Value)]) -> ((u64, u64), [u64; 4]) {
    let mut d = state();
    let start = at("12:00:00");
    for (after, v) in lines {
        add_at(&mut d, start + after, "", v.clone());
    }
    (d.log.days[&(start / DAY_MS)], Dash::counts(&d.prompts()))
}

#[test]
fn reached_by_injection_alone() {
    let lines = [(0, recall("a", 20, &["m/x"])), (1000, recall("b", 20, &[]))];
    assert_eq!(reached(&lines), ((2, 1), [1, 0, 0, 1]));
}

#[test]
fn a_pick_within_180_s_reaches_the_newest_recall_of_its_session() {
    let lines = [
        (0, recall("a", 20, &[])),
        (200_000, recall("a", 20, &[])),
        (380_000, deliver("a", "m/y")),
        (381_000, deliver("a", "m/z")),
    ];
    assert_eq!(reached(&lines), ((2, 1), [0, 1, 0, 1]));
    // The first recall is also within 180 s, but the second one is newer.
    let lines = [
        (0, recall("a", 20, &["m/x"])),
        (1000, recall("a", 20, &[])),
        (2000, deliver("a", "m/y")),
    ];
    assert_eq!(reached(&lines), ((2, 2), [1, 1, 0, 0]));
}

#[test]
fn a_pick_older_than_180_s_is_not_counted() {
    let lines = [(0, recall("a", 20, &[])), (180_001, deliver("a", "m/y"))];
    assert_eq!(reached(&lines), ((1, 0), [0, 0, 0, 1]));
}

#[test]
fn a_pick_of_another_session_is_not_counted() {
    let lines = [(0, recall("a", 20, &[])), (1000, deliver("b", "m/y"))];
    assert_eq!(reached(&lines), ((1, 0), [0, 0, 0, 1]));
}

#[test]
fn recall_and_pick_count_once_as_by_recall() {
    let lines = [(0, recall("a", 20, &["m/x"])), (1000, deliver("a", "m/y"))];
    assert_eq!(reached(&lines), ((1, 1), [1, 0, 0, 0]));
}

#[test]
fn a_prompt_with_only_a_pushed_record_counts_as_handoff_record() {
    let lines = [(0, pushed("a", 20, &["r/handoffs/x"], &[]))];
    assert_eq!(reached(&lines), ((1, 1), [0, 0, 1, 0]));
}

#[test]
fn a_pushed_record_and_a_gate_injection_count_by_recall() {
    let lines = [(0, pushed("a", 20, &["r/handoffs/x", "m/y"], &["m/y"]))];
    assert_eq!(reached(&lines), ((1, 1), [1, 0, 0, 0]));
}

#[test]
fn a_pushed_record_and_a_pick_count_by_pick_only() {
    let lines = [
        (0, pushed("a", 20, &["r/handoffs/x"], &[])),
        (1000, deliver("a", "m/y")),
    ];
    assert_eq!(reached(&lines), ((1, 1), [0, 1, 0, 0]));
}

#[test]
fn a_feed_line_names_the_handoff_record() {
    let mut d = state();
    d.tab = Tab::Live;
    add(
        &mut d,
        "14:00:00",
        APP,
        pushed(A, 20, &[&app("handoffs/me--one")], &[]),
    );
    assert!(screen(&mut d, 80, 24).contains("memory  handoff one "));
    add(
        &mut d,
        "14:01:00",
        APP,
        pushed(A, 20, &[&app("handoffs/me--two"), &app("b")], &[&app("b")]),
    );
    assert!(screen(&mut d, 80, 24).contains("memory  recall b   handoff two "));
}

#[test]
fn the_percent_per_day_leaves_a_gap_on_a_day_without_prompts() {
    assert_eq!(
        percent_runs(&[(4, 2), (0, 0), (3, 1), (2, 2)]),
        [vec![(0.0, 50.0)], vec![(2.0, 33.0), (3.0, 100.0)]]
    );
    let d = month();
    let first = d.today - 29;
    let percents: Vec<(f64, f64)> = (0..30u64)
        .filter(|&i| i != 11)
        .map(|i| {
            let prompts = 6 + (i * 7) % 9;
            let reached = prompts.min(1 + (i * 3) % 5);
            (i as f64, (reached * 100 / prompts) as f64)
        })
        .collect();
    let runs = percent_runs(&d.reach_days(first));
    assert_eq!(runs.concat(), percents);
    assert_eq!(runs.iter().map(Vec::len).collect::<Vec<_>>(), [11, 18]);
    assert!(!d.log.days.contains_key(&(first + 11)));
    assert!(d.log.lines.iter().all(|e| e.at >= now() - DAY_MS));
}

#[test]
fn the_parts_of_the_bar_fill_its_width() {
    assert_eq!(parts([64, 32, 16, 16], 8), [4, 2, 1, 1]);
    for counts in [[36, 15, 4, 65], [1, 1, 1, 0], [0, 0, 0, 1], [1, 0, 0, 999]] {
        assert_eq!(parts(counts, 64).iter().sum::<u64>(), 64, "{counts:?}");
    }
}

#[test]
fn no_prompt_in_24_hours_shows_a_line_in_place_of_the_bar() {
    let mut d = state();
    d.log.newest_at = Some(now() - HOUR_MS);
    let got = rows(&mut d, 120, 36);
    assert!(
        got[2].starts_with("│  No prompts in the last 24 h."),
        "{}",
        got[2]
    );
    assert!(!got.iter().any(|r| r.contains("by recall")));
}

#[test]
fn without_colour_no_cell_has_one() {
    for (mut d, colour) in [
        (on(Tab::Overview), false),
        (on(Tab::Live), false),
        (month(), false),
        (month(), true),
    ] {
        d.color = colour;
        let terminal = draw_in(&mut d, 120, 36);
        let cells = terminal.backend().buffer().content();
        let coloured = cells
            .iter()
            .any(|c| c.fg != Color::Reset || c.bg != Color::Reset);
        assert_eq!(coloured, colour);
    }
}

#[test]
fn the_current_tab_is_reversed() {
    for (tab, x) in [(Tab::Overview, 20), (Tab::Live, 32), (Tab::Trends, 44)] {
        let terminal = draw_in(&mut on(tab), 120, 36);
        let reversed: Vec<u16> = (0..120)
            .filter(|&x| {
                terminal.backend().buffer()[(x, 0)]
                    .modifier
                    .contains(Modifier::REVERSED)
            })
            .collect();
        assert!(reversed.contains(&x), "{tab:?} {reversed:?}");
        assert!(reversed.len() <= 11);
    }
}

#[test]
fn a_narrow_chart_keeps_the_newest_value() {
    let mut minutes = [0u64; 60];
    minutes[59] = 1;
    assert_eq!(ui::spread(&minutes, 36).last(), Some(&1));
    assert_eq!(ui::spread(&[1, 2], 4), [1, 1, 2, 2]);
}

#[test]
fn a_feed_paused_before_the_first_line_keeps_its_message() {
    let mut d = state();
    d.tab = Tab::Live;
    press(&mut d, KeyCode::Char(' '));
    let before = rows(&mut d, 80, 24);
    d.log.newest_at = Some(now());
    add(&mut d, "14:24:00", APP, recall(A, 20, &[]));
    assert_eq!(rows(&mut d, 80, 24)[6..22], before[6..22]);
}

#[test]
fn a_day_without_a_search_is_not_a_memory_count_of_0() {
    let mut d = month();
    d.daily.rows.last_mut().unwrap().1["index_size"] = json!(0);
    assert!(screen(&mut d, 120, 36).contains(" 372 on 10 Dec "));
}

/// The braille cells inside the panel whose title holds `title`, without its y axis labels.
fn plotted(rows: &[String], title: &str) -> usize {
    let top = rows.iter().position(|r| r.contains(title)).unwrap();
    let left = rows[top][..rows[top].find(title).unwrap()]
        .chars()
        .rev()
        .position(|c| c == '╭')
        .map(|back| rows[top][..rows[top].find(title).unwrap()].chars().count() - back - 1)
        .unwrap();
    rows[top + 1..]
        .iter()
        .map(|r| r.chars().skip(left).collect::<String>())
        .take_while(|r| !r.starts_with('╰'))
        .map(|r| {
            r.chars()
                .skip(1)
                .take_while(|&c| c != '╭' && c != '╮')
                .filter(|c| ('\u{2801}'..='\u{28ff}').contains(c))
                .count()
        })
        .sum()
}

#[test]
fn a_lone_day_between_empty_days_draws_its_point() {
    let mut d = state();
    d.tab = Tab::Trends;
    let title = "prompts that got a memory";
    assert_eq!(plotted(&rows(&mut d, 120, 36), title), 0);
    add_at(&mut d, now() - 10 * DAY_MS, "", recall("a", 20, &["m/x"]));
    assert_eq!(plotted(&rows(&mut d, 120, 36), title), 1);
}

#[test]
fn a_small_screen_shows_each_warning_in_full_and_folds_what_is_fine() {
    let mut d = state();
    let error = "recall search: database disk image is malformed while reading the memory index of github.com/acme/app, retry later";
    let reason = "curl: (6) could not resolve host release-assets.example.invalid after 3 attempts";
    add(
        &mut d,
        "14:02:00",
        "",
        json!({"event": "error", "cmd": "habits", "error": error}),
    );
    add(
        &mut d,
        "09:00:00",
        "",
        json!({"event": "update", "step": "plugin", "result": "failed", "reason": reason}),
    );
    add(&mut d, "14:00:00", APP, recall(A, 20, &[]));
    let got = rows(&mut d, 80, 24);
    // The text of the health panel, without its borders and the spaces that wrapping moved.
    let left = got
        .iter()
        .find_map(|r| r.find("╭ health").map(|i| r[..i].chars().count()))
        .unwrap();
    let text: String = got
        .iter()
        .flat_map(|r| r.chars().skip(left + 1))
        .filter(|c| !"│╭╮╰╯─●· ".contains(*c))
        .collect();
    assert!(got.iter().any(|r| r.starts_with("│ ● extraction, recall fine ")), "{}", got.join("\n"));
    for (_, _, want) in d.health().into_iter().filter(|(_, warns, _)| *warns) {
        let want: String = want.chars().filter(|&c| !"· ".contains(c)).collect();
        assert!(text.contains(&want), "{want}\n{}", got.join("\n"));
    }
}

#[test]
fn a_warning_is_bold() {
    let row = rows(&mut busy(), 120, 36)
        .iter()
        .position(|r| r.contains("errors     warning"))
        .unwrap() as u16;
    let terminal = draw_in(&mut busy(), 120, 36);
    let buffer = terminal.backend().buffer();
    let bold: String = (0..120)
        .map(|x| &buffer[(x, row)])
        .filter(|c| c.modifier.contains(Modifier::BOLD) && c.fg == ui::PEACH)
        .map(|c| c.symbol())
        .collect();
    assert_eq!(bold.trim_end(), "warning");
}

#[test]
fn without_colour_the_four_marks_differ() {
    for (width, height) in [(120, 36), (80, 24)] {
        let mut d = on(Tab::Overview);
        d.color = false;
        let got = screen(&mut d, width, height);
        let mut marks: Vec<char> = ["by recall", "by pick only", "handoff record", "no memory"]
            .iter()
            .map(|name| {
                let before = &got[..got.find(&format!(" {name} ")).unwrap()];
                before.chars().next_back().unwrap()
            })
            .collect();
        assert!(marks.iter().all(|&m| m > ' '), "{marks:?}");
        marks.sort();
        marks.dedup();
        assert_eq!(marks.len(), 4);
    }
}

#[test]
fn the_small_legend_cuts_nothing_at_the_floor() {
    let mut d = state();
    let mut n = 0;
    let mut prompt = |d: &mut Dash, injected: &[&str], candidates: &[&str], picked: bool| {
        n += 1;
        let sid = format!("s{n}");
        add(d, "14:00:00", "", pushed(&sid, 20, injected, candidates));
        if picked {
            add(d, "14:00:01", "", deliver(&sid, "m/p"));
        }
    };
    for _ in 0..400 {
        prompt(&mut d, &["m/a"], &["m/a"], false);
    }
    for _ in 0..150 {
        prompt(&mut d, &[], &[], true);
    }
    for _ in 0..120 {
        prompt(&mut d, &["r/handoffs/x"], &[], false);
    }
    for _ in 0..650 {
        prompt(&mut d, &[], &[], false);
    }
    let got = screen(&mut d, 70, 21);
    for entry in [
        "by recall 400",
        "by pick only 150",
        "handoff record 120",
        "no memory 650",
        " 670 of 1320 · 50% ",
    ] {
        assert!(got.contains(entry), "{entry}\n{got}");
    }
}

#[test]
fn a_narrow_update_row_keeps_its_versions_whole() {
    let mut d = state();
    d.tab = Tab::Live;
    add(
        &mut d,
        "14:00:00",
        "",
        json!({"event": "update", "step": "binary", "result": "updated", "from": "0.20.0", "to": "0.21.0"}),
    );
    for (width, want) in [
        (80, "update  binary 0.20.0 to 0.21.0"),
        (46, "update  0.20.0 to 0.21.0"),
        (40, "update  to 0.21.0"),
    ] {
        let got = screen(&mut d, width, 9);
        assert!(got.contains(want), "{width}\n{got}");
    }
    let failed = "plugin failed: wants 1.2.3 here";
    assert_eq!(ui::cut_whole(failed, 25), "plugin failed: wants …");
    assert_eq!(ui::cut_whole(failed, 28), "plugin failed: wants 1.2.3 …");
}

#[test]
fn the_feed_and_most_used_name_a_memory_the_same_way() {
    let mut d = state();
    let record = app("handoffs/me--fix-login");
    let line = pushed(A, 20, &[&record, "global/use-pnpm"], &["global/use-pnpm"]);
    add(&mut d, "14:00:00", APP, line);
    let overview = screen(&mut d, 120, 36);
    d.tab = Tab::Live;
    let live = screen(&mut d, 120, 36);
    assert!(
        live.contains("memory  recall use-pnpm   handoff fix-login "),
        "{live}"
    );
    for name in ["fix-login", "use-pnpm"] {
        assert!(overview.contains(&format!("│   1  {name}")), "{overview}");
    }
    assert!(!overview.contains("me--") && !overview.contains("global/"));
    // The filter still finds the full address.
    d.filter = "handoffs/me--fix".into();
    assert!(screen(&mut d, 120, 36).contains("handoff fix-login"));
}

#[test]
fn a_version_is_whole_or_absent() {
    let mut d = on(Tab::Live);
    d.version = "10.100.1000".into();
    assert!(rows(&mut d, 80, 24)[0].starts_with(" ◆ monot 10.100.1000  "));
    assert!(rows(&mut d, 40, 9)[0].starts_with(" ◆ monot  Overview "));
}

#[test]
fn a_pick_joins_the_line_of_its_prompt_when_it_arrives() {
    let mut d = state();
    d.tab = Tab::Live;
    add(&mut d, "14:00:00", APP, recall(A, 20, &[]));
    let feed = |d: &mut Dash| rows(d, 80, 24)[6..9].join("\n");
    assert!(feed(&mut d).contains("· 1 prompt, no memory needed"));
    add(&mut d, "14:00:05", APP, deliver(A, &app("a")));
    assert!(feed(&mut d).contains("│ 14:00  app          memory  pick a "));
    assert!(!feed(&mut d).contains("no memory"));
    add(&mut d, "14:01:00", APP, recall(A, 20, &[&app("b")]));
    add(&mut d, "14:01:05", APP, deliver(A, &app("c")));
    assert!(feed(&mut d).contains("memory  recall b   pick c "));
    // Too late for a prompt, the pick keeps its own line.
    add(&mut d, "14:10:00", APP, deliver(A, &app("d")));
    assert!(feed(&mut d).contains("pick    delivered d · 798 chars"));
}

#[test]
fn a_paused_feed_does_not_change_and_its_folds_do_not_grow() {
    let mut d = on(Tab::Live);
    press(&mut d, KeyCode::Char(' '));
    let before = rows(&mut d, 120, 36);
    assert!(before[7].contains("· PAUSED, 0 new"), "{}", before[7]);

    // This one would grow the fold at the bottom of the feed.
    add(&mut d, "14:23:59", APP, recall(A, 20, &[]));
    add(&mut d, "14:24:00", APP, recall(A, 20, &[]));
    add(&mut d, "14:24:01", APP, deliver(A, &app("late-pick")));
    add(&mut d, "14:24:02", APP, recall(A, 20, &[]));
    for _ in 0..3 {
        add(&mut d, "14:24:03", APP, mcp(A, "stats", json!({})));
    }
    d.now += 5 * 60_000;
    d.log.lines.drain(..100);
    let after = rows(&mut d, 120, 36);
    assert!(after[7].contains("· PAUSED, 5 new"), "{}", after[7]);
    assert_eq!(after[..7], before[..7]);
    assert_eq!(after[8..], before[8..]);

    press(&mut d, KeyCode::Char(' '));
    let live = screen(&mut d, 120, 36);
    assert!(live.contains("late-pick") && live.contains("· 2 prompts, no memory needed"));
}

#[test]
fn r_narrows_the_overview_and_the_live_feed() {
    let mut d = on(Tab::Overview);
    assert!(!press(&mut d, KeyCode::Char('r')));
    let got = screen(&mut d, 120, 36);
    assert!(got.contains("repo app · newest"));
    assert!(got.contains(" 62 of 124 · 50% "), "{got}");
    assert!(got.contains("in 30 days, all repos"), "{got}");
    assert!(!got.contains("add-cart-api") && !got.contains("guest cart"), "{got}");
    d.tab = Tab::Live;
    let got = screen(&mut d, 120, 36);
    assert!(!got.contains(" shop "), "{got}");
    assert!(got.contains("-            error"));
    assert!(got.contains("r all repos"));
    d.tab = Tab::Trends;
    assert!(rows(&mut d, 120, 36)[0].contains("all repos"));
}

#[test]
fn a_filter_and_its_count() {
    let mut d = on(Tab::Live);
    press(&mut d, KeyCode::Char('/'));
    for c in "History".chars() {
        press(&mut d, KeyCode::Char(c));
    }
    let got = rows(&mut d, 120, 36);
    assert!(got[7].contains("· /History · 1 of "), "{}", got[7]);
    assert!(
        got[8].contains("tool    history search · 8 hits"),
        "{}",
        got[8]
    );
    assert!(got[9].trim_matches(['│', ' ']).is_empty(), "{}", got[9]);
    assert!(got[35].starts_with("/History") && got[35].ends_with("enter keep  esc clear"));
}

#[test]
fn a_narrowed_feed_drops_a_pick_error_of_another_repo() {
    let mut d = busy();
    let pick = |sid: &str, why: &str| json!({"event": "pick", "session": sid, "skip": "unpublished", "error": why});
    add(&mut d, "14:23:00", SHOP, pick(S, "late in shop"));
    add(&mut d, "14:23:01", APP, pick(A, "late in app"));
    press(&mut d, KeyCode::Char('r'));
    let picks: Vec<String> = feed::items(&d.log.lines)
        .iter()
        .map(|i| i.detail())
        .filter(|t| t.starts_with("pick: "))
        .collect();
    assert_eq!(picks.len(), 2);
    d.tab = Tab::Live;
    let got = screen(&mut d, 120, 36);
    assert!(got.contains("pick: late in app") && !got.contains("late in shop"));
}

#[test]
fn hidden_lines_alone_leave_the_feed_empty_without_the_quiet_message() {
    let mut d = state();
    d.tab = Tab::Live;
    add(
        &mut d,
        "14:00:00",
        SHOP,
        json!({"event": "pushed", "session": S}),
    );
    add(
        &mut d,
        "14:00:00",
        SHOP,
        json!({"event": "dedupe", "session": S}),
    );
    assert!(!screen(&mut d, 80, 24).contains("No line"));
    d.narrow = true;
    assert!(screen(&mut d, 80, 24).contains("No line from github.com/acme/app in the last 24 h."));
    add(
        &mut d,
        "14:01:00",
        APP,
        json!({"event": "dedupe", "session": A}),
    );
    assert!(!screen(&mut d, 80, 24).contains("No line"));
}

#[test]
fn the_errors_warning() {
    let mut d = state();
    assert_eq!(d.health()[0], ("errors", false, "none in 24 h".to_string()));
    add(
        &mut d,
        "14:02:00",
        "",
        json!({"event": "error", "cmd": "habits", "error": "database is locked"}),
    );
    assert_eq!(
        d.health()[0],
        (
            "errors",
            true,
            "1 in 24 h · newest habits 22 min ago: database is locked".to_string()
        )
    );
    add(
        &mut d,
        "14:23:00",
        APP,
        json!({"event": "pick", "skip": "error", "error": "no\u{1b}[2J answer"}),
    );
    let got = screen(&mut d, 120, 36);
    assert!(
        got.contains("newest pick 1 min ago") && !got.contains('\u{1b}'),
        "{got}"
    );
}

#[test]
fn the_extraction_warning() {
    let mut d = state();
    d.due = vec![now() - 3 * HOUR_MS, now() - HOUR_MS / 2];
    d.failed = 10;
    add(
        &mut d,
        "12:24:00",
        "",
        json!({"event": "extract", "stop": "rate limited"}),
    );
    assert_eq!(
        d.health()[1],
        ("extraction", true, "2 due, oldest quiet for 3 h · 0 failed in 24 h, 10 in all · stopped 2 h ago: rate limited".to_string())
    );
    d.due = vec![];
    add(
        &mut d,
        "14:24:00",
        APP,
        json!({"event": "extract", "strike": "invalid json", "strikes": 3, "failed": true}),
    );
    assert_eq!(
        d.health()[1],
        (
            "extraction",
            true,
            "0 due · 1 failed in 24 h, 10 in all".to_string()
        )
    );
}

#[test]
fn the_updates_warning() {
    let mut d = state();
    add(
        &mut d,
        "09:00:00",
        "",
        json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"}),
    );
    assert_eq!(
        d.health()[2],
        (
            "updates",
            true,
            "binary 0.21.0 · plugin update failed 5 h ago: exit status 1".to_string()
        )
    );
    let got = screen(&mut d, 80, 24);
    assert!(got.contains("● updates    warning"), "{got}");
}

#[test]
fn a_plugin_failure_older_than_the_newest_binary_check_does_not_warn() {
    let mut d = state();
    let plugin = || json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"});
    let binary = |result: &str| json!({"event": "update", "step": "binary", "result": result, "reason": "no network"});
    add(&mut d, "09:00:00", "", plugin());
    add(&mut d, "10:00:00", "", binary("current"));
    assert_eq!(d.health()[2], ("updates", false, "binary 0.21.0".to_string()));
    add(&mut d, "10:00:00", "", plugin());
    assert!(d.health()[2].1, "the plugin step of the same run failed");
    add(&mut d, "11:00:00", "", binary("failed"));
    assert_eq!(d.health()[2], ("updates", true, "binary 0.21.0 · binary update failed 3 h ago: no network".to_string()));
    add(&mut d, "11:00:05", "", plugin());
    assert!(d.health()[2].2.contains("plugin update failed"), "{}", d.health()[2].2);
}

#[test]
fn extraction_turned_off_does_not_warn_on_waiting_sessions() {
    let mut d = state();
    d.due = vec![now() - 3 * HOUR_MS];
    add(
        &mut d,
        "12:24:00",
        "",
        json!({"event": "extract", "off": extract::OFF}),
    );
    let (_, warns, text) = d.health()[1].clone();
    assert!(!warns);
    assert_eq!(
        text,
        "1 due, oldest quiet for 3 h · 0 failed in 24 h, 0 in all · off 2 h ago: extract = false in extract.toml"
    );
    add(
        &mut d,
        "14:24:00",
        "",
        json!({"event": "extract", "off": "unknown provider x in extract.toml"}),
    );
    assert!(d.health()[1].1);
}

fn db() -> Connection {
    Connection::open_in_memory().unwrap()
}

fn folder(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("monot-dashboard-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    path
}

/// The text inside the panels, as one run of words.
fn words(d: &mut Dash, tab: Tab) -> String {
    d.tab = tab;
    screen(d, 80, 24)
        .replace(['│', '╭', '╮', '╰', '╯', '─'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_new_install(mut d: Dash) {
    d.tick(&db(), now());
    d.home = HOME.into();
    let message = "No log line yet. Monot writes /Users/dev/.monot/log/monot.jsonl when a session \
                   starts with Monot, and each line shows here.";
    for tab in [Tab::Overview, Tab::Live] {
        let got = words(&mut d, tab);
        assert!(got.contains("no log line yet"), "{got}");
        assert!(got.contains(message), "{got}");
    }
}

#[test]
fn a_missing_home() {
    let mut d = state();
    d.home = folder("frame-missing");
    assert_new_install(d);
}

#[test]
fn an_empty_home() {
    let mut d = state();
    d.home = folder("frame-empty");
    fs::create_dir_all(&d.home).unwrap();
    let home = d.home.clone();
    assert_new_install(d);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_quiet_home() {
    let mut d = state();
    d.log.newest_at = Some(now() - 3 * DAY_MS);
    assert!(words(&mut d, Tab::Overview).contains("No prompts in the last 24 h."));
    let got = words(&mut d, Tab::Live);
    assert!(got.contains("newest 3 days ago"), "{got}");
    assert!(screen(&mut d, 120, 36).contains("newest log line 3 days ago"));
    assert!(got.contains("No log line in the last 24 h."));
    d.narrow = true;
    assert!(
        words(&mut d, Tab::Live).contains("No line from github.com/acme/app in the last 24 h.")
    );
}

#[test]
fn an_unreadable_log() {
    let mut d = state();
    d.log.error = Some("permission denied".into());
    let message = "Cannot read /Users/dev/.monot/log/monot.jsonl: permission denied. The dashboard tries again every second.";
    for tab in [Tab::Overview, Tab::Live] {
        let got = words(&mut d, tab);
        assert!(got.contains(message), "{got}");
        let header = &rows(&mut d, 120, 36)[0];
        assert!(
            header.ends_with("all repos · cannot read the log: permission denied"),
            "{header}"
        );
    }
}

/// The Trends tab on made-up daily rows, the first one today and each next one a day older.
fn useful(daily: &[Value]) -> Vec<String> {
    let mut d = state();
    d.tab = Tab::Trends;
    let mut text = String::new();
    for (i, row) in daily.iter().enumerate() {
        let mut row = row.clone();
        row["day"] = json!(&record::iso((now() / 1000) as u64 - i as u64 * 86400)[..10]);
        text += &format!("{row}\n");
    }
    d.daily = Daily::parse(text.as_bytes());
    rows(&mut d, 120, 36)
}

fn share(screen: &[String], overall: &str) -> bool {
    screen.iter().any(|l| l.contains(&format!(" {overall} overall ")))
}

#[test]
fn the_useful_rate_counts_picks() {
    let injected = |yes, judged| json!({"used_signal": {"yes": yes, "judged": judged}});
    let picked = |yes, judged| json!({"picks_used": {"yes": yes, "judged": judged}});
    let only = useful(&[picked(3, 4), picked(6, 8)]);
    assert!(share(&only, "75%"), "{only:#?}");
    assert_eq!(only, useful(&[injected(3, 4), injected(6, 8)]));
}

#[test]
fn the_useful_rate_adds_injections_and_picks() {
    let both = useful(&[json!({"used_signal": {"yes": 1, "judged": 2}, "picks_used": {"yes": 3, "judged": 8}})]);
    assert!(share(&both, "40%"), "{both:#?}");
}

#[test]
fn an_old_row_without_picks_used_still_counts() {
    let month = useful(&[
        json!({"used_signal": {"yes": 0, "judged": 0}, "picks_used": {"yes": 3, "judged": 4}}),
        json!({"used_signal": {"yes": 1, "judged": 4}}),
    ]);
    assert!(share(&month, "50%"), "{month:#?}");
}

#[test]
fn the_useful_rate_adds_every_route_of_a_pushed_record() {
    let pushed = useful(&[json!({"push_used": {"compact": {"yes": 1, "judged": 2}, "settle": {"yes": 2, "judged": 8}}})]);
    assert!(share(&pushed, "30%"), "{pushed:#?}");
}

#[test]
fn the_useful_rate_adds_all_five_kinds() {
    let all = useful(&[json!({
        "used_signal": {"yes": 1, "judged": 2}, "picks_used": {"yes": 1, "judged": 3},
        "push_used": {"settle": {"yes": 1, "judged": 5}}, "hot_used": {"yes": 4, "judged": 10},
        "grep_used": {"yes": 6, "judged": 10},
    })]);
    assert!(share(&all, "43%"), "{all:#?}");
}

#[test]
fn the_useful_rate_leaves_out_the_typed_and_codex_blocks() {
    let again = json!({"push_used": {"settle": {"yes": 0, "judged": 9}}, "hot_used": {"yes": 0, "judged": 9}});
    let month = useful(&[json!({"hot_used": {"yes": 3, "judged": 4}, "typed": again, "codex": again})]);
    assert!(share(&month, "75%"), "{month:#?}");
}

#[test]
fn counted_rows_stay_without_a_rows_file_and_a_newer_file_wins() {
    let mut r = Reader::new("counted");
    let days = |d: &Dash| d.daily.rows.iter().map(|r| r.1["day"].clone()).collect::<Vec<_>>();
    r.tick(0);
    r.dash.take_counted(b"{\"day\": \"2026-12-02\"}\n");
    r.tick(1000);
    assert_eq!(days(&r.dash), ["2026-12-02"]);
    r.put("stats/daily.jsonl", "{\"day\": \"2026-12-03\"}\n");
    r.tick(2000);
    assert_eq!(days(&r.dash), ["2026-12-03"]);
}

#[test]
fn no_daily_stats() {
    let mut d = state();
    let got = words(&mut d, Tab::Trends);
    assert!(
        got.contains(
            "No daily stats yet. The stats job writes /Users/dev/.monot/stats/daily.jsonl at the start of a \
             session, at most once a day. The last 24 h are on the Overview tab."
        ),
        "{got}"
    );
    assert!(got.contains("30 days · no prompts"), "{got}");
    d.daily.error = Some("permission denied".into());
    assert!(
        words(&mut d, Tab::Trends)
            .contains("Cannot read /Users/dev/.monot/stats/daily.jsonl: permission denied.")
    );
}

#[test]
fn ages_round_down_and_change_unit() {
    let (min, hour) = (60_000, HOUR_MS);
    let cases = [
        (59_999, "59 s"),
        (min, "1 min"),
        (59 * min, "59 min"),
        (60 * min, "1 h"),
        (47 * hour, "47 h"),
        (48 * hour, "2 days"),
        (-5, "0 s"),
    ];
    for (ms, want) in cases {
        assert_eq!(age(ms), want);
    }
}

#[test]
fn a_repo_name_of_13_characters_is_cut() {
    let mut d = state();
    d.tab = Tab::Live;
    for (time, name) in [("14:00:00", "twelve-chars"), ("14:00:01", "thirteen-char")] {
        add(
            &mut d,
            time,
            &format!("github.com/acme/{name}"),
            json!({"event": "mcp", "tool": "stats"}),
        );
    }
    let got = screen(&mut d, 80, 24);
    assert!(got.contains("14:00  twelve-chars tool    stats"), "{got}");
    assert!(got.contains("14:00  thirteen-ch… tool    stats"), "{got}");
}
#[test]
fn every_other_feed_detail_reads_as_decided() {
    let mut d = state();
    d.tab = Tab::Live;
    let a = app("a");
    let cases = [
        (
            mcp("s", "recall", json!({"addresses": [a, a, a]})),
            "tool    recall search · 3 memories",
        ),
        (
            mcp("s", "remember", json!({"address": a})),
            "tool    remember a",
        ),
        (
            mcp("s", "remember", json!({"dropped": "aws-access-token"})),
            "tool    remember refused: aws-access-token",
        ),
        (
            mcp("s", "remember", json!({"outcome": "look-alikes", "look_alikes": 2})),
            "tool    remember not stored yet · 2 look-alikes",
        ),
        (
            mcp("s", "remember", json!({"outcome": "repeat", "of": a})),
            "tool    remember already stored a",
        ),
        (
            mcp("s", "remember", json!({"outcome": "replaced", "address": a})),
            "tool    remember a",
        ),
        (
            mcp("s", "forget", json!({"address": a})),
            "tool    forget a",
        ),
        (mcp("s", "stats", json!({})), "tool    stats"),
        (
            mcp("s", "history", json!({"mode": "list", "sessions": 12})),
            "tool    history list · 12 sessions",
        ),
        (
            mcp(
                "s",
                "history",
                json!({"mode": "read", "of": "3f2a9c1d-0000"}),
            ),
            "tool    history read 3f2a9c1d",
        ),
        (
            json!({"event": "pick_drop", "memory": a, "reason": "ledger"}),
            "pick    dropped a: already in context",
        ),
        (
            json!({"event": "grep_match", "memories": [a, app("b")], "chars": 240}),
            "grep    delivered a, b · 240 chars",
        ),
        (
            json!({"event": "extract", "strike": "invalid json", "strikes": 1, "failed": false}),
            "extract strike 1 of 3: invalid json",
        ),
        (
            json!({"event": "extract", "strike": "invalid json", "strikes": 3, "failed": true}),
            "extract failed after 3 strikes: invalid json",
        ),
        (
            json!({"event": "extract", "off": "no extract.toml"}),
            "extract off: no extract.toml",
        ),
        (
            json!({"event": "extract", "to": 1, "proposed": 1, "new": 1, "dropped": {"empty": 2}, "cost": 0.42}),
            "extract 1 fact: 1 new, 2 dropped · 0.42 USD",
        ),
        (
            json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"}),
            "update  plugin failed: exit status 1",
        ),
    ];
    for (v, want) in cases {
        add(&mut d, "14:00:00", APP, v);
        let row = rows(&mut d, 120, 36)
            .into_iter()
            .rfind(|r| r.starts_with("│ 14:00"))
            .unwrap();
        assert_eq!(
            row.trim_end_matches('│').trim_end(),
            format!("│ 14:00  app          {want}")
        );
    }
    let before = feed::items(&d.log.lines).len();
    for event in [
        "dedupe",
        "pushed",
        "skipped",
        "settled",
        "hop",
        "trunk",
        "ledger_cleared",
        "retired",
        "restore",
    ] {
        add(&mut d, "14:00:00", APP, json!({"event": event}));
    }
    add(
        &mut d,
        "14:00:00",
        APP,
        json!({"event": "pick", "skip": "cap"}),
    );
    add(
        &mut d,
        "14:00:00",
        APP,
        json!({"event": "pick_drop", "memory": null, "reason": "late"}),
    );
    add(
        &mut d,
        "14:00:00",
        APP,
        json!({"event": "update", "step": "binary", "result": "current"}),
    );
    assert_eq!(feed::items(&d.log.lines).len(), before);
    for rule in ["b", "a", "b"] {
        add(
            &mut d,
            "14:00:01",
            APP,
            json!({"event": "redacted", "session": "s", "rule": rule, "section": "flag"}),
        );
    }
    add(
        &mut d,
        "14:00:01",
        APP,
        json!({"event": "redacted", "session": "s", "rule": "a", "section": "command"}),
    );
    let details: Vec<String> = feed::items(&d.log.lines)
        .iter()
        .skip(before)
        .map(|i| i.detail())
        .collect();
    assert_eq!(
        details,
        ["3 redacted (a, b) in flag", "1 redacted (a) in command"]
    );
}

fn key(d: &mut Dash, c: char) {
    press(d, KeyCode::Char(c));
}

#[test]
fn q_and_control_c_quit_and_tabs_switch() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mut d = busy();
    assert_eq!(d.tab, Tab::Overview);
    assert!(press(&mut d, KeyCode::Char('q')));
    assert!(d.key(ctrl_c));
    assert!(!press(&mut d, KeyCode::Char('c')));
    for want in [Tab::Live, Tab::Trends, Tab::Overview] {
        press(&mut d, KeyCode::Tab);
        assert_eq!(d.tab, want);
    }
    for (c, want) in [('3', Tab::Trends), ('2', Tab::Live), ('1', Tab::Overview)] {
        key(&mut d, c);
        assert_eq!(d.tab, want);
    }
    for tab in [Tab::Overview, Tab::Trends] {
        d.tab = tab;
        for code in [
            KeyCode::Char('e'),
            KeyCode::Char('/'),
            KeyCode::Char(' '),
            KeyCode::Up,
        ] {
            press(&mut d, code);
        }
        assert!(!d.unfolded && !d.typing && d.paused.is_none());
    }
    key(&mut d, 'r');
    assert!(!d.narrow, "Trends stays all repos");
    d.tab = Tab::Live;
    key(&mut d, '/');
    key(&mut d, '3');
    assert_eq!((d.tab, d.filter.as_str()), (Tab::Live, "3"));
    assert!(d.key(ctrl_c));
}

#[test]
fn r_narrows_only_inside_a_repo() {
    let mut d = busy();
    key(&mut d, 'r');
    assert!(d.narrow);
    key(&mut d, 'r');
    assert!(!d.narrow);
    d.here = None;
    key(&mut d, 'r');
    assert!(!d.narrow);
    assert!(!screen(&mut d, 80, 24).contains("this repo"));
}

#[test]
fn slash_types_a_filter_that_enter_keeps_and_esc_clears() {
    let mut d = on(Tab::Live);
    for code in [
        KeyCode::Char('/'),
        KeyCode::Char('q'),
        KeyCode::Char('x'),
        KeyCode::Backspace,
        KeyCode::Enter,
    ] {
        assert!(!press(&mut d, code));
    }
    assert_eq!((d.filter.as_str(), d.typing), ("q", false));
    key(&mut d, '/');
    assert_eq!((d.filter.as_str(), d.typing), ("q", true));
    press(&mut d, KeyCode::Esc);
    assert_eq!((d.filter.as_str(), d.typing), ("", false));
}

#[test]
fn space_pauses_and_resumes_and_the_arrows_scroll() {
    let mut d = on(Tab::Live);
    let last = |d: &mut Dash| rows(d, 80, 24)[21].clone();
    let newest = last(&mut d);
    assert!(newest.contains("1 prompt, no memory needed"), "{newest}");
    key(&mut d, ' ');
    assert!(d.paused.is_some());
    key(&mut d, ' ');
    assert!(d.paused.is_none());
    press(&mut d, KeyCode::Down);
    assert!(d.paused.is_none(), "down while following does nothing");
    press(&mut d, KeyCode::Up);
    key(&mut d, 'k');
    assert!(d.paused.is_some(), "scrolling up pauses");
    assert!(last(&mut d).contains("shop         memory  recall use-pnpm   handoff add-cart-api"));
    press(&mut d, KeyCode::Down);
    key(&mut d, 'j');
    assert_eq!(last(&mut d), newest);
    assert!(d.paused.is_some());
    press(&mut d, KeyCode::PageUp);
    assert_ne!(last(&mut d), newest);
    press(&mut d, KeyCode::PageDown);
    assert_eq!(last(&mut d), newest);
    for (home, end) in [
        (KeyCode::Home, KeyCode::End),
        (KeyCode::Char('g'), KeyCode::Char('G')),
    ] {
        press(&mut d, home);
        let first = rows(&mut d, 80, 24)[6].clone();
        assert!(first.contains("memory  recall"), "{first}");
        press(&mut d, end);
        assert!(d.paused.is_none());
        assert_eq!(last(&mut d), newest);
    }
}

struct Reader {
    dash: Dash,
    db: Connection,
    now: i64,
}

impl Reader {
    fn new(name: &str) -> Reader {
        let now = now_ms();
        let home = folder(name);
        fs::create_dir_all(home.join("log")).unwrap();
        Reader {
            dash: Dash::new(home, None, "0.20.0".into(), now - HOUR_MS),
            db: db(),
            now,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dash.home.join(rel)
    }

    fn put(&self, rel: &str, text: &str) {
        fs::create_dir_all(self.path(rel).parent().unwrap()).unwrap();
        fs::write(self.path(rel), text).unwrap();
    }

    fn append(&self, text: &str) {
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path("log/monot.jsonl"))
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn line(&self, ago: i64, mut v: Value) -> String {
        v["at"] = json!(self.now - ago);
        format!("{v}\n")
    }

    fn tick(&mut self, later: i64) {
        self.dash.tick(&self.db, self.now + later);
    }

    fn names(&self) -> Vec<String> {
        self.dash
            .log
            .lines
            .iter()
            .map(|e| e.v["n"].as_str().unwrap_or("").to_string())
            .collect()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dash.home);
    }
}

fn named(n: &str) -> Value {
    json!({"event": "habits", "n": n})
}

#[test]
fn reader_01_a_line_without_a_newline_waits_for_the_rest() {
    let mut r = Reader::new("partial");
    let two = r.line(5, named("two"));
    r.append(&r.line(10, named("one")));
    r.append(&two[..10]);
    r.tick(0);
    assert_eq!(r.names(), ["one"]);
    r.append(&two[10..]);
    r.tick(1000);
    assert_eq!(r.names(), ["one", "two"]);
}

#[test]
fn reader_02_a_line_that_is_not_json_is_skipped() {
    let mut r = Reader::new("not-json");
    r.append(&format!(
        "not json\n\u{0}\u{0}\n{}",
        r.line(5, named("one"))
    ));
    r.tick(0);
    assert_eq!(r.names(), ["one"]);
    assert_eq!(r.dash.log.error, None);
}

#[test]
fn reader_03_a_line_without_at_is_skipped() {
    let mut r = Reader::new("no-at");
    r.append(&format!("{}\n{}", named("zero"), r.line(5, named("one"))));
    r.tick(0);
    assert_eq!(r.names(), ["one"]);
}

#[test]
fn reader_04_a_shrunk_log_is_read_again() {
    let mut r = Reader::new("shrink");
    r.append(&(r.line(10, named("one")) + &r.line(9, named("two"))));
    r.tick(0);
    r.put("log/monot.jsonl", &r.line(8, named("six")));
    r.tick(1000);
    assert_eq!(r.names(), ["six"]);
}

#[test]
fn reader_05_a_replaced_log_is_read_again() {
    let mut r = Reader::new("replaced");
    r.append(&r.line(10, named("one")));
    r.tick(0);
    r.put(
        "log/new",
        &(r.line(9, named("new")) + &r.line(8, named("newer"))),
    );
    fs::rename(r.path("log/new"), r.path("log/monot.jsonl")).unwrap();
    r.tick(1000);
    assert_eq!(r.names(), ["new", "newer"]);
}

#[test]
fn reader_06_a_deleted_log_counts_as_empty() {
    let mut r = Reader::new("deleted");
    r.append(&r.line(10, named("one")));
    r.tick(0);
    fs::remove_file(r.path("log/monot.jsonl")).unwrap();
    r.tick(1000);
    assert!(r.names().is_empty() && r.dash.log.newest_at.is_none() && r.dash.log.error.is_none());
    r.append(&r.line(1, named("back")));
    r.tick(2000);
    assert_eq!(r.names(), ["back"]);
}

#[test]
fn reader_07_lines_age_past_24_hours_and_memory_uses_past_7_days() {
    let mut r = Reader::new("age");
    let used = |n: &str| json!({"event": "deliver", "n": n, "memory": format!("m/{n}")});
    r.append(
        &(r.line(7 * DAY_MS + 1000, used("old"))
            + &r.line(DAY_MS + 1000, used("out"))
            + &r.line(DAY_MS - 1000, used("edge"))
            + &r.line(10, used("fresh"))),
    );
    r.tick(0);
    assert_eq!(r.names(), ["edge", "fresh"]);
    let uses = |r: &Reader| r.dash.log.uses.len();
    assert_eq!(uses(&r), 3);
    r.tick(2000);
    assert_eq!((r.names(), uses(&r)), (vec!["fresh".to_string()], 3));
}

#[test]
fn reader_08_an_old_update_line_stays_while_it_is_the_newest_of_its_step() {
    let mut r = Reader::new("old-update");
    let update = |step: &str, result: &str| json!({"event": "update", "step": step, "result": result, "reason": "no network"});
    r.append(
        &(r.line(5 * DAY_MS, update("binary", "failed"))
            + &r.line(4 * DAY_MS, update("plugin", "failed"))),
    );
    r.append(&r.line(3 * DAY_MS, update("plugin", "current")));
    r.tick(0);
    assert!(r.names().is_empty());
    let (_, warns, text) = r.dash.health()[2].clone();
    assert!(warns);
    assert_eq!(
        text,
        "binary 0.20.0 · binary update failed 5 days ago: no network"
    );
    r.append(&r.line(
        1000,
        json!({"event": "update", "step": "binary", "result": "updated", "to": "0.20.1"}),
    ));
    r.append(&r.line(500, update("binary", "current")));
    r.tick(1000);
    assert_eq!(
        r.dash.health()[2].clone(),
        (
            "updates",
            false,
            "binary 0.20.0 · 0.20.1 installed, restart the dashboard".to_string()
        )
    );
}

#[test]
fn reader_09_a_quiet_log_keeps_its_newest_time() {
    let mut r = Reader::new("quiet");
    r.append(&(r.line(5 * DAY_MS, named("one")) + &r.line(3 * DAY_MS, named("two"))));
    r.tick(0);
    r.tick(1000);
    assert!(r.names().is_empty());
    assert_eq!(r.dash.log.newest_at, Some(r.now - 3 * DAY_MS));
}

#[test]
fn reader_10_a_line_keeps_the_branch_it_was_read_with() {
    let mut r = Reader::new("branch");
    let line = |ago| r.line(ago, json!({"event": "habits", "session": "s1"}));
    let (first, second) = (line(10), line(5));
    r.put(
        "sessions/s1.json",
        r#"{"repo": "github.com/acme/app", "branch": "one"}"#,
    );
    r.append(&first);
    r.tick(0);
    r.put(
        "sessions/s1.json",
        r#"{"repo": "github.com/acme/app", "branch": "two"}"#,
    );
    r.append(&second);
    r.tick(1000);
    let branches: Vec<_> = r
        .dash
        .log
        .lines
        .iter()
        .map(|e| e.branch.as_deref())
        .collect();
    assert_eq!(branches, [Some("one"), Some("two")]);
    assert_eq!(r.dash.log.lines[0].repo.as_deref(), Some(APP));
}

#[test]
fn reader_11_an_unreadable_log_clears_when_a_read_works() {
    let mut r = Reader::new("unreadable");
    fs::create_dir_all(r.path("log/monot.jsonl/inside")).unwrap();
    r.tick(0);
    assert!(r.dash.log.error.is_some());
    fs::remove_dir_all(r.path("log/monot.jsonl")).unwrap();
    r.append(&r.line(10, named("one")));
    r.tick(1000);
    assert_eq!(
        (r.dash.log.error.as_deref(), r.names()),
        (None, vec!["one".to_string()])
    );
}

#[test]
fn a_held_queue_entry_is_due_again_only_once_its_transcript_grows() {
    let mut r = Reader::new("extract-held");
    r.put("transcript.jsonl", "made-up turns\n");
    let entry = json!({"transcript": r.path("transcript.jsonl"), "cursor": 0, "held": 14, "ended": true});
    r.put("extract/s1.json", &entry.to_string());
    r.tick(0);
    assert_eq!(r.dash.due.len(), 0);
    r.put("transcript.jsonl", "made-up turns\nand one more\n");
    r.append(&r.line(1, json!({"event": "extract", "session": "s9", "to": 3})));
    r.tick(1000);
    assert_eq!(r.dash.due.len(), 1);
}

#[test]
fn reader_12_an_extract_line_starts_a_queue_scan() {
    let mut r = Reader::new("extract-scan");
    r.append(&r.line(10, named("one")));
    r.tick(0);
    r.put("transcript.jsonl", "made-up turns\n");
    let entry = json!({"transcript": r.path("transcript.jsonl"), "cursor": 0, "ended": true, "failed": false});
    r.put("extract/s1.json", &entry.to_string());
    r.put(
        "extract/s2.json",
        &json!({"transcript": r.path("gone.jsonl"), "ended": true}).to_string(),
    );
    r.put(
        "extract/s3.json",
        &json!({"transcript": r.path("gone.jsonl"), "failed": true}).to_string(),
    );
    r.tick(1000);
    assert_eq!((r.dash.due.len(), r.dash.failed), (0, 0));
    r.append(&r.line(1, json!({"event": "extract", "session": "s9", "to": 3})));
    r.tick(2000);
    assert_eq!((r.dash.due.len(), r.dash.failed), (1, 1));
    assert!(r.path("extract/s2.json").exists());
}

fn tree(path: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    for item in fs::read_dir(path).unwrap().flatten() {
        let path = item.path();
        if path.is_dir() {
            out.push((path.clone(), vec![]));
            tree(&path, out);
        } else {
            out.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    out.sort();
}

#[test]
fn the_dashboard_changes_nothing_under_the_home() {
    let mut r = Reader::new("read-only");
    r.append(&r.line(
        10,
        json!({"event": "recall", "session": "s1", "injected": ["m/a"]}),
    ));
    r.append("half a line");
    r.put(
        "sessions/s1.json",
        r#"{"repo": "github.com/acme/app", "branch": "one"}"#,
    );
    r.put("transcript.jsonl", "made-up turns\n");
    r.put("extract/lock", "");
    r.put(
        "extract/s1.json",
        &json!({"transcript": r.path("transcript.jsonl"), "ended": true}).to_string(),
    );
    r.put(
        "extract/s2.json",
        &json!({"transcript": r.path("gone.jsonl"), "ended": true}).to_string(),
    );
    r.put(
        "stats/daily.jsonl",
        "{\"day\": \"2026-12-01\", \"written_at\": 1796200000000}\n",
    );
    let mut before = vec![];
    tree(&r.dash.home, &mut before);
    for later in [0, 1000, 2000, SCAN_MS as i64 + 1000] {
        r.tick(later);
    }
    assert_eq!((r.dash.due.len(), r.dash.daily.rows.len()), (1, 1));
    for tab in Tab::ALL {
        r.dash.tab = tab;
        rows(&mut r.dash, 80, 24);
    }
    let mut after = vec![];
    tree(&r.dash.home, &mut after);
    assert_eq!(before, after);
}

#[test]
fn start_checks_stop_before_the_screen() {
    let home = Path::new(HOME);
    let check = |term, tty, listed| start_check(term, tty, home, listed);
    assert_eq!(
        check("dumb", false, Ok(())).unwrap_err(),
        "dashboard needs a terminal that can move the cursor, and TERM is dumb"
    );
    assert_eq!(
        check("xterm", false, Ok(())).unwrap_err(),
        "dashboard needs a terminal; run monot dashboard in your own terminal, not through a pipe or a coding agent's tool"
    );
    let denied = io::Error::from_raw_os_error(13);
    assert_eq!(
        check("xterm", true, Err(denied)).unwrap_err(),
        "cannot read /Users/dev/.monot: Permission denied (os error 13)"
    );
    assert_eq!(
        check("xterm", true, Err(io::ErrorKind::NotFound.into())),
        Ok(())
    );
    assert_eq!(check("", true, Ok(())), Ok(()));
}

#[test]
fn counted_uses_the_singular_only_for_one() {
    assert_eq!(counted(0, "prompt", "prompts"), "0 prompts");
    assert_eq!(counted(1, "prompt", "prompts"), "1 prompt");
    assert_eq!(counted(2, "prompt", "prompts"), "2 prompts");
}

#[test]
fn one_prompt_in_the_last_hour_is_not_1_prompts() {
    let mut d = state();
    add_at(
        &mut d,
        now() - 120_000,
        APP,
        recall("one00001-session", 20, &[&app("deploy-steps")]),
    );
    d.tab = Tab::Live;
    let got = screen(&mut d, 120, 36);
    assert!(got.contains(" 1 prompt · peak 1/min "), "{got}");
    assert!(!got.contains("1 prompts"), "{got}");
}

/// A line of Codex's worker or hooks.
fn coded(mut v: Value) -> Value {
    v["coding_agent"] = json!("codex");
    v
}

#[test]
fn the_extraction_check_keeps_the_newest_result_of_each_worker() {
    let mut d = state();
    let stop = json!({"event": "extract", "session": "cx000001", "stop": "codex: not logged in"});
    add(&mut d, "14:09:40", "", coded(stop));
    add(
        &mut d,
        "14:23:40",
        "",
        json!({"event": "extract", "session": A, "to": 20, "proposed": 0}),
    );
    let skip =
        json!({"event": "extract", "session": "cx000002", "to": 9, "skip": "model provider"});
    add(&mut d, "14:23:50", "", coded(skip));
    assert_eq!(
        d.health()[1].2,
        "0 due · 0 failed in 24 h, 0 in all · Codex stopped 15 min ago: codex: not logged in"
    );
    add(
        &mut d,
        "14:24:00",
        "",
        coded(json!({"event": "extract", "session": "cx000003", "to": 5})),
    );
    assert_eq!(d.health()[1].2, "0 due · 0 failed in 24 h, 0 in all");
}

#[test]
fn a_later_run_of_either_worker_ends_extraction_turned_off() {
    let mut d = state();
    d.due = vec![now() - 3 * HOUR_MS];
    add(
        &mut d,
        "12:24:00",
        "",
        coded(json!({"event": "extract", "off": extract::OFF})),
    );
    assert!(!d.health()[1].1);
    add(
        &mut d,
        "14:23:00",
        "",
        json!({"event": "extract", "session": A, "to": 20}),
    );
    let (_, warns, text) = d.health()[1].clone();
    assert!(warns && !text.contains("off"), "{text}");
}

#[test]
fn the_feed_reads_the_lines_of_codex_sessions() {
    let mut d = state();
    let skip =
        json!({"event": "extract", "session": "cx000001", "to": 9, "skip": "model provider"});
    add(&mut d, "14:20:00", APP, coded(skip));
    let unread = json!({"event": "unread", "session": "cx000002", "codex_version": "0.180.0"});
    add(&mut d, "14:21:00", APP, coded(unread));
    let damaged = json!({"event": "unread", "session": "cx000003", "codex_version": ""});
    add(&mut d, "14:22:00", SHOP, coded(damaged));
    add(
        &mut d,
        "14:23:00",
        "",
        coded(json!({"event": "extract", "skip": "account", "sessions": 2})),
    );
    d.tab = Tab::Live;
    let got = screen(&mut d, 160, 36);
    for text in [
        "no facts: the session uses another model provider",
        "cannot read this session of Codex 0.180.0",
        "cannot read this session of Codex ",
        "2 Codex sessions wait: they did not run under the ChatGPT account that is signed in now",
    ] {
        assert!(got.contains(text), "{text}\n{got}");
    }
    assert!(!got.contains("0 facts"), "{got}");
    assert!(!d.health()[0].1, "an unread line is no error of Monot's");
}

#[test]
fn the_extraction_check_warns_while_codex_unread_exists() {
    let mut r = Reader::new("codex-unread");
    r.put("codex-unread", "0.180.0\n");
    r.tick(0);
    let (_, warns, text) = r.dash.health()[1].clone();
    assert!(warns);
    assert_eq!(
        text,
        "0 due · 0 failed in 24 h, 0 in all · cannot read the session files of Codex 0.180.0"
    );
    fs::remove_file(r.path("codex-unread")).unwrap();
    r.tick(SCAN_MS as i64);
    assert!(!r.dash.health()[1].1);
}

/// A made-up Codex transcript under the reader's own Codex home, `folder` below it, last active at `active`.
fn rollout(r: &Reader, folder: &str, sid: &str, account: &str, active: &str) -> (PathBuf, u64) {
    let name = format!("rollout-2026-01-05T10-00-00-{sid}.jsonl");
    let meta = json!({"type": "session_meta", "payload": {"id": sid, "model_provider": "openai",
        "creator_account_id": account}});
    let done =
        json!({"timestamp": active, "type": "event_msg", "payload": {"type": "task_complete"}});
    let text = format!("{meta}\n{done}\n");
    r.put(&format!("codex/{folder}/{name}"), &text);
    (r.path(&format!("codex/sessions/{name}")), text.len() as u64)
}

fn queued(r: &Reader, sid: &str, transcript: &Path, more: Value) {
    let mut entry =
        json!({"transcript": transcript, "coding_agent": "codex", "cursor": 0, "ended": true});
    entry
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    r.put(&format!("extract/{sid}.json"), &entry.to_string());
}

#[test]
fn a_codex_session_is_due_by_the_size_the_worker_sees() {
    let mut r = Reader::new("codex-due");
    r.dash.codex_home = r.path("codex");
    // Archived since the hook named it, with 100 bytes of older files before it.
    let (path, size) = rollout(&r, "archived_sessions", "s1", "me", "2026-01-05T10:00:00Z");
    queued(
        &r,
        "s1",
        &path,
        json!({"inherited": 100, "cursor": size + 99}),
    );
    let (path, size) = rollout(&r, "sessions", "s2", "me", "2026-01-05T10:00:00Z");
    queued(
        &r,
        "s2",
        &path,
        json!({"inherited": 100, "cursor": size + 100}),
    );
    queued(
        &r,
        "s3",
        &r.path("codex/sessions/rollout-2026-01-05T10-00-00-gone.jsonl"),
        json!({}),
    );
    r.tick(0);
    assert_eq!(r.dash.due.len(), 1);

    // Still in its quiet half hour by its own last line, whatever the file's time.
    let recent = record::iso((r.now / 1000) as u64 - 60);
    let (path, _) = rollout(&r, "sessions", "s4", "me", &recent);
    queued(&r, "s4", &path, json!({"ended": false}));
    r.tick(SCAN_MS as i64);
    assert_eq!(r.dash.due.len(), 1);
}

#[test]
fn a_session_that_waits_for_its_account_is_counted_and_not_due() {
    let mut r = Reader::new("codex-waits");
    r.dash.codex_home = r.path("codex");
    r.put("codex/auth.json", r#"{"tokens": {"account_id": "me"}}"#);
    for (sid, account) in [("s1", "other"), ("s2", "me"), ("s3", "other")] {
        let (path, _) = rollout(&r, "sessions", sid, account, "2026-01-05T10:00:00Z");
        queued(&r, sid, &path, json!({}));
    }
    r.tick(0);
    assert_eq!(r.dash.due.len(), 1);
    let (_, _, text) = r.dash.health()[1].clone();
    assert!(
        text.ends_with(
            "0 in all · 2 Codex sessions wait: they did not run under the ChatGPT account that is signed in now"
        ),
        "{text}"
    );
    fs::remove_file(r.path("extract/s3.json")).unwrap();
    r.tick(SCAN_MS as i64);
    assert!(r.dash.health()[1].2.ends_with(
        "· 1 Codex session waits: it did not run under the ChatGPT account that is signed in now"
    ));
}

#[test]
fn the_feed_names_the_coding_agent_when_two_work_and_a_filter_always_finds_it() {
    let mut d = state();
    d.tab = Tab::Live;
    add(&mut d, "14:20:00", APP, recall(A, 20, &[&app("deploy-steps")]));
    let one = screen(&mut d, 120, 36);
    assert!(!one.contains("Claude Code"), "{one}");
    add(&mut d, "14:21:00", APP, coded(recall("cx000001", 20, &[&app("use-pnpm")])));
    add(&mut d, "14:22:00", "", json!({"event": "extract", "stop": "new binary"}));
    let two = screen(&mut d, 120, 36);
    for row in [
        "app          Claude Code  memory  recall deploy-steps",
        "app          Codex        memory  recall use-pnpm",
        "-            -            extract stopped: new binary",
    ] {
        assert!(two.contains(row), "{row}\n{two}");
    }
    // 90 columns inside 2 borders and 2 columns of padding.
    assert!(screen(&mut d, 94, 24).contains("Codex "));
    let narrow = screen(&mut d, 93, 24);
    assert!(!narrow.contains("Codex "), "{narrow}");
    for (filter, kept, left) in [
        ("codex", "use-pnpm", "deploy-steps"),
        ("claude code", "deploy-steps", "use-pnpm"),
    ] {
        d.filter = filter.into();
        let got = screen(&mut d, 80, 24);
        assert!(got.contains(&format!("/{filter} · 1 of 3")), "{got}");
        assert!(got.contains(kept) && !got.contains(left), "{got}");
    }
}

#[test]
fn an_opencode_session_is_due_once_archived_and_waits_for_its_login() {
    let mut r = Reader::new("opencode-queue");
    // Built in memory, because the binary opens OpenCode's database in one place only.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(include_str!("../../tests/opencode/schema.sql")).unwrap();
    conn.execute_batch("CREATE TABLE project (id text PRIMARY KEY); INSERT INTO project VALUES ('p');
        INSERT INTO credential (id, integration_id, label, value, active, time_created, time_updated)
        VALUES ('old', 'acme', '', '{}', 0, 1, 1), ('new', 'acme', '', '{}', 1, 2, 2)").unwrap();
    let recent = r.now - 60_000;
    for (sid, archived, login) in [("ses_archived", Some(recent), "new"), ("ses_open", None, "new"), ("ses_login", Some(recent), "old")] {
        conn.execute("INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated, time_archived)
            VALUES (?1, 'p', 's', '/w', '2.7.0', ?2, ?2, ?3)", rusqlite::params![sid, recent, archived]).unwrap();
        for (seq, kind, data) in [
            (1, "user", json!({"text": "Count the heron."})),
            (2, "assistant", json!({"credentialID": login, "model": {"providerID": "acme", "id": "m"}, "time": {"created": recent, "completed": recent}})),
        ] {
            conn.execute("INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
                rusqlite::params![format!("{sid}{seq}"), sid, kind, seq, recent, data.to_string()]).unwrap();
        }
        queued(&r, sid, &r.path("opencode.db").join(sid), json!({"coding_agent": "opencode", "ended": false}));
    }
    conn.execute("VACUUM INTO ?1", [r.path("opencode.db").to_str().unwrap()]).unwrap();
    r.put("opencode-unread", "2.9.0\n");
    r.tick(0);
    assert_eq!(r.dash.due, [recent], "the open one is still in its quiet half hour");
    let (_, warns, text) = r.dash.health()[1].clone();
    let want = "1 OpenCode session waits: it did not run under the login that OpenCode uses now for its model provider · cannot read the sessions of OpenCode 2.9.0";
    assert!(warns && text.ends_with(want), "{text}");
}

#[test]
fn the_feed_and_the_extraction_check_read_the_lines_of_opencode() {
    let mut d = state();
    let of = |mut v: Value| {
        v["coding_agent"] = json!("opencode");
        v
    };
    add(&mut d, "14:09:40", APP, of(json!({"event": "extract", "session": "ses_1", "stop": "opencode: made-up limit"})));
    add(&mut d, "14:10:00", APP, of(json!({"event": "unread", "session": "ses_2", "opencode_version": "2.9.0"})));
    add(&mut d, "14:23:40", "", json!({"event": "extract", "session": A, "to": 20, "proposed": 0}));
    assert!(d.health()[1].2.ends_with("OpenCode stopped 15 min ago: opencode: made-up limit"), "{}", d.health()[1].2);
    d.tab = Tab::Live;
    d.filter = "opencode".into();
    let got = screen(&mut d, 160, 36);
    assert!(got.contains("cannot read this session of OpenCode 2.9.0") && got.contains("/opencode · 2 of 3"), "{got}");
}

#[test]
fn a_log_line_says_which_memory_it_wrote() {
    let dedupe = |action: &str| json!({"event": "dedupe", "action": action, "address": "m/a"});
    let remember = |outcome: &str| mcp(A, "remember", json!({"outcome": outcome, "address": "m/a"}));
    for (line, want) in [
        (dedupe("new"), Some(("m/a", false))),
        (dedupe("replace"), Some(("m/a", true))),
        (dedupe("reconcile"), Some(("m/a", true))),
        (json!({"event": "dedupe", "action": "reconcile", "address": "m/a", "why": "older"}), None),
        (dedupe("skip"), None),
        (dedupe("dropped"), None),
        (remember("stored"), Some(("m/a", false))),
        (remember("replaced"), Some(("m/a", true))),
        (remember("repeat"), None),
        (mcp(A, "recall", json!({"address": "m/a"})), None),
    ] {
        assert_eq!(learned(&line), want, "{line}");
    }
}

#[test]
fn the_overview_shows_what_each_learned_memory_says_once_and_newest_first() {
    let mut d = state();
    assert!(words(&mut d, Tab::Overview).contains("Nothing new in the last 24 h."));
    fact(&mut d, "09:00:00", APP, A, ("new", "port", "The port is 5432."));
    fact(&mut d, "10:00:00", SHOP, S, ("new", "cents", "Prices are cents."));
    fact(&mut d, "11:00:00", APP, A, ("replace", "port", "The port is 5433."));
    fact(&mut d, "12:00:00", APP, A, ("new", "gone", "Deleted since."));
    d.texts.insert(app("gone"), None);
    add(&mut d, "13:00:00", APP, mcp(A, "remember", json!({"outcome": "stored", "address": "global/plain"})));
    d.texts.insert("global/plain".into(), Some("Write plain words.".into()));
    let got = rows(&mut d, 120, 36);
    let from = got.iter().position(|r| r.contains("learned · last 24 h")).unwrap();
    assert!(got[from].contains(" 3 memories "), "{}", got[from]);
    let shown: Vec<&str> = got[from + 1..from + 5].iter().map(|r| r.trim_matches(['│', ' '])).collect();
    let want = [
        "13:00  all repos    Write plain words.",
        "11:00  app          changed: The port is 5433.",
        "10:00  shop         Prices are cents.",
        "",
    ];
    assert_eq!(shown, want);
    d.narrow = true;
    assert!(!screen(&mut d, 120, 36).contains("Prices are cents."));
}

#[test]
fn a_full_panel_counts_the_learned_memories_it_leaves_out() {
    let mut d = state();
    for i in 0..30 {
        fact(&mut d, "14:00:00", APP, A, ("new", &format!("fact-{i}"), &format!("Fact number {i}.")));
    }
    let got = screen(&mut d, 80, 24);
    let shown = got.matches("Fact number").count();
    assert!(got.contains(&format!("… {} more in the Live feed", 30 - shown)), "{got}");
    // At the smallest size the learned memories take the rows of the most used ones.
    add(&mut d, "14:01:00", APP, recall(A, 20, &[&app("fact-1")]));
    assert!(screen(&mut d, 80, 24).contains("most used memories"));
    let floor = screen(&mut d, 70, 18);
    assert!(floor.contains("Make the terminal at least 70 by 21"), "{floor}");
    add(&mut d, "14:02:00", "", json!({"event": "error", "cmd": "habits", "error": "database is locked"}));
    add(&mut d, "14:03:00", "", json!({"event": "update", "step": "plugin", "result": "failed", "reason": "exit status 1"}));
    let floor = screen(&mut d, 70, 21);
    assert!(floor.contains("learned") && !floor.contains("most used memories"), "{floor}");
}

#[test]
fn a_tall_screen_wraps_a_long_text_and_a_small_one_cuts_it() {
    let mut d = state();
    let long = format!("{} end.", "The build needs the generated client first. ".repeat(4).trim_end());
    fact(&mut d, "14:00:00", APP, A, ("new", "long", &long));
    assert!(screen(&mut d, 120, 36).contains("first. end."));
    let small = screen(&mut d, 80, 24);
    assert!(small.contains("…") && !small.contains("end."), "{small}");
}

#[test]
fn the_useful_rate_is_on_the_overview_once_a_memory_was_judged() {
    let mut d = state();
    add(&mut d, "14:00:00", APP, recall(A, 20, &[]));
    d.daily.rows = vec![(d.today, judged_row(0, 0))];
    assert!(!screen(&mut d, 120, 36).contains("useful rate"));
    // A row from before the 30 days counts on neither tab.
    d.daily.rows = vec![(d.today - 30, judged_row(9, 9)), (d.today, judged_row(1, 4))];
    let got = screen(&mut d, 120, 36);
    assert!(got.contains("useful rate 25%  the assistant used 1 of the 4 memories that Monot judged in 30 days"), "{got}");
    d.tab = Tab::Trends;
    assert!(screen(&mut d, 120, 36).contains(" 25% overall "));
}

#[test]
fn the_recall_check_says_when_recall_last_added_a_memory_and_never_warns() {
    let mut d = state();
    let check = |d: &Dash| (d.health()[3].1, d.health()[3].2.clone());
    assert_eq!(check(&d), (false, "on · added no memory yet".into()));
    add(&mut d, "13:24:40", APP, recall(A, 20, &["m/a"]));
    // A handoff record is not from recall.
    add(&mut d, "13:50:00", APP, pushed(A, 25, &["m/handoffs/b"], &[]));
    for _ in 0..200 {
        add(&mut d, "14:00:00", APP, recall(A, 20, &[]));
    }
    assert_eq!(check(&d), (false, "on · last added a memory 1 h ago".into()));
}

#[test]
fn a_memory_is_read_once_and_again_after_it_changes() {
    let mut r = Reader::new("texts");
    let memory = |says: &str| format!("---\nname: port\ndescription: {says}\n---\n\nBody.\n");
    let written = |r: &Reader, action: &str| r.line(1, json!({"event": "dedupe", "session": "s1", "action": action, "address": "x/y/z/port"}));
    r.put("repos/x/y/z/port.md", &memory("The port is 5432."));
    r.append(&written(&r, "new"));
    r.tick(0);
    assert_eq!(r.dash.text("x/y/z/port"), Some("The port is 5432."));
    r.put("repos/x/y/z/port.md", &memory("The port is 5433."));
    r.tick(1000);
    assert_eq!(r.dash.text("x/y/z/port"), Some("The port is 5432."), "no line names a change yet");
    r.append(&written(&r, "replace"));
    r.tick(2000);
    assert_eq!(r.dash.text("x/y/z/port"), Some("The port is 5433."));
    fs::remove_file(r.path("repos/x/y/z/port.md")).unwrap();
    r.append(&r.line(1, mcp("s1", "forget", json!({"address": "x/y/z/port"}))));
    r.tick(3000);
    assert_eq!(r.dash.text("x/y/z/port"), None);
}

#[test]
fn the_token_panel_names_a_cost_only_when_there_is_one() {
    let mut d = month();
    assert!(screen(&mut d, 120, 36).contains("Monot's own model tokens · 5.7M · 0.90 USD"), "{}", screen(&mut d, 120, 36));
    for (_, row) in &mut d.daily.rows {
        (row["extraction_cost"], row["pick_cost"]) = (json!(0.0), json!(0.0));
    }
    let got = screen(&mut d, 120, 36);
    assert!(got.contains("model tokens · 5.7M ") && !got.contains("USD"), "{got}");
    assert!(!screen(&mut d, 99, 36).contains("model tokens"));
    assert_eq!([950, 9999, 45_600, 5_000_000, 5_640_000].map(short), ["950", "9999", "45k", "5M", "5.6M"]);
}

#[test]
fn the_token_panel_says_when_tokens_are_not_counted() {
    let mut d = month();
    let calls = json!({"model_tokens": {"picks": {"runs": 3, "input": 0, "output": 0}}});
    d.daily.rows.last_mut().unwrap().1["opencode"] = calls;
    let got = screen(&mut d, 100, 36);
    assert!(got.contains("own model tokens · at least 5.7M · 0.90 USD "), "{got}");
    let mut d = month();
    d.daily.rows[0].1.as_object_mut().unwrap().remove("model_tokens");
    let got = screen(&mut d, 100, 36);
    assert!(got.contains("own model tokens · at least 5.6M · 0.90 USD "), "{got}");
    for (_, row) in &mut d.daily.rows {
        row.as_object_mut().unwrap().remove("model_tokens");
        (row["extraction_cost"], row["pick_cost"]) = (json!(0.0), json!(0.0));
    }
    let got = screen(&mut d, 100, 36);
    assert!(got.contains("Monot's own model tokens · none counted "), "{got}");
}

#[test]
fn a_memory_that_changes_does_not_change_the_paused_feed() {
    let mut d = on(Tab::Live);
    fact(&mut d, "14:24:00", APP, A, ("new", "port", "The port is 5432."));
    d.filter = "5432".into();
    press(&mut d, KeyCode::Char(' '));
    let before = rows(&mut d, 120, 36);
    assert!(before.iter().any(|r| r.contains("The port is 5432.")), "{before:?}");
    fact(&mut d, "14:24:10", APP, A, ("replace", "port", "The port is 5433."));
    assert_eq!(rows(&mut d, 120, 36), before);
    press(&mut d, KeyCode::Char(' '));
    assert!(!screen(&mut d, 120, 36).contains("The port is"));
}

#[test]
fn the_filter_finds_the_coding_agent_of_a_line_without_a_session() {
    let mut d = state();
    d.tab = Tab::Live;
    add(&mut d, "14:24:00", "", json!({"event": "extract", "stop": "new binary", "coding_agent": "codex"}));
    d.filter = "codex".into();
    assert_eq!(d.feed(true).len(), 1);
}

#[test]
fn the_useful_rate_shows_on_a_day_without_prompts_and_always_with_its_days() {
    let mut d = state();
    d.daily.rows = vec![(d.today, judged_row(183, 310))];
    d.log.newest_at = Some(now() - 2 * DAY_MS);
    let got = screen(&mut d, 120, 36);
    assert!(got.contains("No prompts in the last 24 h.") && got.contains("useful rate 59%  the assistant used 183 of the 310"), "{got}");
    d.narrow = true;
    let got = screen(&mut d, 70, 36);
    assert!(got.contains("useful rate 59%  30 days, all repos"), "{got}");
}

#[test]
fn a_wide_character_takes_two_columns() {
    let says = "測試資料庫使用連接埠5433";
    assert_eq!(cut(says, 24), says);
    assert_eq!(cut(says, 23), "測試資料庫使用連接埠54…");
    assert_eq!(cut(says, 8), "測試資…");
    assert_eq!(wrap(says, 10, 10), ["測試資料庫", "使用連接埠", "5433"]);
    assert_eq!(wrap("測試", 1, 1), ["測", "試"]);
    assert_eq!(fit(vec!["測試".into(), "資料庫".into()], 8).width(), 7);

    let mut d = state();
    fact(&mut d, "14:24:00", APP, A, ("new", "port", &says.repeat(8)));
    let got = screen(&mut d, 120, 36).replace([' ', '│', '\n'], "");
    assert!(got.contains(&says.repeat(8)), "{got}");
}
