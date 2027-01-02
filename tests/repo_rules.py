#!/usr/bin/env python3
"""The rules of this repo that a machine can check. CI runs this file on every PR; it needs only Python 3.

    python3 tests/repo_rules.py
"""
import ast
import glob
import hashlib
import html
import importlib.util
import json
import math
import os
import re
import subprocess
import sysconfig
import unittest

os.chdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
STDLIB = os.path.realpath(sysconfig.get_path("stdlib"))
SITE = "https://monot.dev/"
DOCS = sorted(glob.glob("website/docs/*.html"))
PAGES = ["website/index.html"] + DOCS
TRACKED = subprocess.run(["git", "ls-files", "-z"], capture_output=True, text=True, check=True).stdout.split("\0")[:-1]
BINARY = (".ico", ".lock", ".mp4", ".png", ".svg", ".webp", ".zst")

# Commands and MCP tools are only ever added: old plugins and old homes call them. Add a new one here.
HOOK_COMMANDS = {"mcp", "handoff", "habits", "recall", "capture", "extract", "pick", "deliver", "update", "github"}
USER_COMMANDS = {"version", "import", "restore", "suggestions", "dashboard", "doctor", "stats", "why", "team"}
MCP_TOOLS = {"recall", "remember", "forget", "flag", "stats", "history"}

# Prefixes of made-up ticket IDs, and words that only look like one. Add a prefix only when it is made up.
MADE_UP_TICKETS = set("ABC DEF DOC GHI JKL KEY KLM LAN MNO PAY PQR PRJ QC QQ QRS TID TUV WAL XYZ ZZZ".split())
# The standards that `NOT_TICKETS` in src/turn.rs keeps out of a record's tickets, and RFC.
NOT_TICKETS = {"SHA", "AES", "ISO", "RSA", "UTF", "RFC", "CVE", "HMAC"}
MADE_UP_USERS = {"a", "code", "dev", "me", "u", "worktrees", "x", "you"}

# A phrase this repo does not use, and the term it uses.
TERMS = {
    "activity stream": "live feed", "auto-updater": "update check", "backtest": "replay", "blacklist": "skip rule",
    "cache hit rate": "cached input share", "chat summary": "memory", "claude code provider": "Plan provider",
    "continuity score": "carry-over", "corpus size": "index size", "critical path": "prompt path",
    "disabled session": "session skip", "downvote": "flag", "false negative": "miss",
    "false positive": "false injection", "filtered prompt": "prompt skip", "hot path": "prompt path",
    "human prompt": "typed by a person", "identifier boost": "identifier rule", "ignored prompt": "prompt skip",
    "kill switch": "off switch", "local provider": "Plan provider", "memory line": "recall line",
    "openrecall": "Monot", "pinned memories": "hot cache", "prefetch": "pick", "related repo": "sibling repo",
    "rerank": "pick", "rules list": "habit list", "secret filter": "secret scan", "seen-set": "session ledger",
    "session summary": "handoff record", "stats view": "dashboard", "subscription provider": "Plan provider",
    "ticket key": "alias", "transcript store": "history cache", "usage table": "uses file",
    "validation set": "held-out set", "working memory": "handoff record",
}

# Numbers that the docs repeat from the code: file, constant, page, the docs' words, seconds or ms per unit.
DAY = 86400
NUMBERS = [
    ("src/index.rs", "GATE", "recall", "A score of %.2f or more", 1),
    ("src/index.rs", "MIN_ROWS", "recall", "fewer than %d memories", 1),
    ("src/index.rs", "MAX_LINES", "recall", "At most %d memories", 1),
    ("src/index.rs", "EXPIRES_SECS", "recall", "Expires after %d days", DAY),
    ("src/index.rs", "FLAG_MS", "recall", "flagged in the last %d days", DAY * 1000),
    ("src/index.rs", "FLAG_MS", "mcp-tools", "the flag clears after %d days", DAY * 1000),
    ("src/record.rs", "RETIRE_SECS", "handoff-records", "for %d days", DAY),
    ("src/extract.rs", "QUIET", "extraction-and-picks", "after %d minutes without a new line", 60),
    ("src/extract.rs", "PICK_CAP", "configuration", "%d by default", 1),
    ("src/update.rs", "DAY", "install", "once every %d hours", 3600),
    ("src/github.rs", "FRESH_MS", "configuration", "expires after %d hour", 3600 * 1000),
    ("src/github.rs", "WAIT_MS", "configuration", "waits %d minutes", 60 * 1000),
    ("src/index.rs", "MIN_ROWS", "team-memory", "fewer than %d memories", 1),
    ("src/team.rs", "SHOWN", "team-memory", "up to %d memories that you sent", 1),
    ("src/team.rs", "RECENT_MS", "team-memory", "in the last %d days", DAY * 1000),
    ("src/index.rs", "FLAG_MS", "team-memory", "for %d days or until its author changes it", DAY * 1000),
]


def read(path):
    with open(path, encoding="utf8") as fh:
        return fh.read()


def words(page):
    page = re.sub(r"<(script|style)\b.*?</\1>", " ", page, flags=re.S)
    return re.sub(r"\s+", " ", html.unescape(re.sub(r"<[^>]+>", "", page)))


def rules(css):
    """(enclosing blocks, selector, declarations) of each innermost block of a style sheet."""
    out, stack, start = [], [], 0
    for m in re.finditer(r"[{}]", css):
        text = css[start:m.start()]
        if m.group() == "{":
            stack.append(text.rpartition(";")[2].strip())
        else:
            out.append((stack[:-1], stack.pop(), text))
        start = m.end()
    return out


class Code(unittest.TestCase):
    def test_eval_imports_only_the_standard_library(self):
        own = {os.path.basename(p)[:-3] for p in glob.glob("eval/*.py")}
        for path in glob.glob("eval/*.py") + [__file__]:
            for node in ast.walk(ast.parse(read(path))):
                names = [a.name for a in node.names] if isinstance(node, ast.Import) else \
                    [node.module] if isinstance(node, ast.ImportFrom) else []
                for name in {n.split(".")[0] for n in names} - own:
                    spec = importlib.util.find_spec(name)
                    home = spec and (spec.origin or "")
                    self.assertTrue(spec and (home in ("built-in", "frozen") or home.startswith(STDLIB) and "site-packages" not in home),
                                    "%s imports %s" % (path, name))

    def test_jev_is_reached_only_through_eval_judge_py(self):
        for path in TRACKED:
            if path.startswith(("src/", "plugin/")) and not path.endswith(BINARY):
                self.assertNotRegex(read(path), r"(?i)\bjev\b|sensibility|typesafe", "%s: the binary never calls Jev" % path)
            elif path.startswith("eval/") and path.endswith(".py") and path != "eval/judge.py":
                self.assertNotRegex(read(path), r"skills/judge|MONOT_JUDGE", "%s: call judge.ask instead" % path)

    def test_commands_and_mcp_tools_are_only_added_and_are_documented(self):
        main, mcp = read("src/main.rs"), read("src/mcp.rs")
        commands = set(re.findall(r'(?:\[|== \[)"([a-z]+)"', main[main.index("fn run("):main.index("fn session_skipped")]))
        tools = set(re.findall(r"#\[tool\(.*?\)\]\s*fn (\w+)", mcp, re.S))
        self.assertEqual(commands, HOOK_COMMANDS | USER_COMMANDS)
        self.assertEqual(tools, MCP_TOOLS)
        reference, llms, tools_page = read("website/docs/reference.html"), read("website/llms.txt"), read("website/docs/mcp-tools.html")
        for c in USER_COMMANDS:
            self.assertIn("<code>monot %s" % c, reference, "website/docs/reference.html")
            self.assertIn("`monot %s" % c, llms, "website/llms.txt")
        for t in MCP_TOOLS:
            self.assertIn('<h2 id="%s">' % t, tools_page, "website/docs/mcp-tools.html")
            self.assertIn("`%s`" % t, llms, "website/llms.txt")

    def test_the_codex_plugin_folder_does_not_change(self):
        folder = hashlib.sha256()
        for path in sorted(p for p in TRACKED if p.startswith("codex-plugin/")):
            with open(path, "rb") as fh:
                folder.update(path.encode() + b"\0" + fh.read() + b"\0")
        self.assertEqual(folder.hexdigest(), "62d152ee9709a15619d26fc8730bcd6103217553b7e90c2996412e88210b18e5",
                         "codex-plugin/ changed. Codex installs it from main, not from a release, so the merge turns Monot off "
                         "for every Codex user until they approve the hooks again. A newer binary that it needs must be released first.")

    def test_the_binary_takes_each_line_that_the_opencode_plugin_runs(self):
        # OpenCode installs opencode-plugin/ from main, so an old plugin can call a new binary for a long time.
        lines = re.search(r"const OPENCODE_LINES.*?\];\n", read("src/main.rs"), re.S).group()
        plugin = read("opencode-plugin/index.js")
        calls = set(re.findall(r'\bhook\("(\w+)", sessionID|\bhook\("(\w+)", data', plugin)) - {("", "")}
        calls = {a or b for a, b in calls} | set(re.findall(r"exec monot (\w+) --opencode", plugin))
        self.assertEqual(calls, {"recall", "handoff", "deliver", "capture", "extract", "off", "mcp"})
        for call in calls:
            self.assertIn('&["%s"],' % call, lines, "a plugin that is installed calls this line")

    def test_the_parts_of_the_opencode_plugin_exist(self):
        parts = json.loads(read("package.json"))["exports"]
        self.assertEqual(sorted(parts), [".", "./tui"])
        for path in parts.values():
            self.assertIn(os.path.normpath(path), TRACKED)

    def test_each_database_is_opened_in_one_place(self):
        opens = [p for p in TRACKED if p.startswith("src/") and p.endswith(".rs")
                 for _ in re.findall(r"Connection::open(?:_with_flags\w*)?\(", read(p))]
        self.assertEqual(sorted(opens), ["src/history.rs", "src/index.rs", "src/opencode.rs"], "use Index::open or index::open_for, also to read")

    def test_the_docs_repeat_the_numbers_of_the_code(self):
        for path, name, page, phrase, unit in NUMBERS:
            value = re.search(r"const %s: [\w:]+ = ([^;]+);" % name, read(path)).group(1)
            value = math.prod(map(float, re.sub(r"Duration::from_secs|[_()]", "", value).split("*")))
            self.assertIn(phrase % (value / unit), words(read("website/docs/%s.html" % page)), "%s of %s" % (name, path))

    def test_constants_that_eval_copies_match_the_code(self):
        number = lambda text: math.prod(map(float, text.replace("_", "").split("*")))
        code = {}
        for path in glob.glob("src/**/*.rs", recursive=True):
            for name, value in re.findall(r"\bconst ([A-Z_]+): \w+ = ([\d_.* ]+);", read(path)):
                code.setdefault(name, set()).add(number(value))
        for path in glob.glob("eval/*.py"):
            for name, value in re.findall(r"^([A-Z_]+) = ([\d_.* ]+?)(?:  #.*)?$", read(path), re.M):
                if name in code:
                    self.assertIn(number(value), code[name], "%s: %s is a copy of the constant in src/" % (path, name))


class Text(unittest.TestCase):
    def test_nothing_private_is_tracked(self):
        for path in TRACKED:
            if path.endswith(".jsonl"):
                self.assertTrue(path.startswith(("eval/public/", "tests/")), "%s: eval data lives in ~/.monot/eval/" % path)
            if path.startswith("third_party/") or path.endswith(BINARY) or os.path.samefile(path, __file__):
                continue
            text = read(path)
            tickets = set(re.findall(r"\b([A-Z]{2,5})-\d{2,5}\b", text)) - MADE_UP_TICKETS - NOT_TICKETS
            self.assertFalse(tickets, "%s: is this ticket prefix made up? See MADE_UP_TICKETS" % path)
            users = set(re.findall(r"/(?:Users|home)/([\w.-]+)", text)) - MADE_UP_USERS
            self.assertFalse(users, "%s: a real home folder? See MADE_UP_USERS" % path)

    def test_the_repo_uses_one_name_for_one_thing(self):
        paths = [p for p in TRACKED if p.startswith(("src/", "eval/", "plugin/")) and p.endswith((".rs", ".py", ".json"))]
        texts = {p: read(p) for p in paths + ["README.md", "website/llms.txt"]}
        texts.update((p, words(read(p))) for p in PAGES)
        for path, text in texts.items():
            for phrase in re.findall(r"(?i)\b(?:%s)\b" % "|".join(map(re.escape, TERMS)), text):
                self.fail("%s: write '%s', not '%s'" % (path, TERMS[phrase.lower()], phrase))


class Site(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.css = re.sub(r"/\*.*?\*/", "", read("website/style.css"), flags=re.S)
        cls.rules = rules(cls.css)

    def test_colours_come_from_root(self):
        colour = r"#[0-9a-fA-F]{3,8}\b|\b(?:rgb|hsl|oklch)a?\("
        for _, selector, body in self.rules:
            if selector != ":root":
                self.assertNotRegex(body, colour, "%s: use a variable of :root" % selector)
        self.assertNotRegex(read("website/site.js"), colour)
        for path in PAGES:
            for style in re.findall(r'\sstyle="([^"]*)"', read(path)):
                self.assertNotRegex(style, colour, path)

    def test_text_colours_pass_wcag_aa(self):
        def tokens(selector):
            return dict(re.findall(r"--([\w-]+):\s*([^;]+);", next(b for o, s, b in self.rules if s == selector and not o)))

        def rgb(name):
            value = theme[name]
            mix = re.match(r"color-mix\(in srgb, var\(--([\w-]+)\) (\d+)%, var\(--([\w-]+)\)\)", value)
            if mix:
                share = int(mix.group(2)) / 100
                return [a * share + b * (1 - share) for a, b in zip(rgb(mix.group(1)), rgb(mix.group(3)))]
            var = re.match(r"var\(--([\w-]+)\)", value)
            return rgb(var.group(1)) if var else [int(value[i:i + 2], 16) / 255 for i in (1, 3, 5)]

        def light(name):
            return sum(w * (c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4)
                       for w, c in zip((0.2126, 0.7152, 0.0722), rgb(name)))

        pairs = [(t, b) for t in ("fg", "muted") for b in ("bg", "area", "area-2")] + [("ink", b) for b in ("lime", "peri", "peach")]
        for theme in (tokens(":root"), {**tokens(":root"), **tokens(".on-ink, .code")}):
            for text, ground in pairs:
                high, low = sorted((light(text), light(ground)), reverse=True)
                self.assertGreaterEqual((high + 0.05) / (low + 0.05), 4.5, "%s on %s, bg %s" % (text, ground, theme["bg"]))

    def test_shapes_are_flat_and_square(self):
        for _, selector, body in self.rules:
            self.assertNotRegex(body, r"border-(?:[a-z-]+-)?radius", "%s: corners are square" % selector)
            self.assertNotRegex(body, r"box-shadow:(?!\s*(?:inset|none))|text-shadow|drop-shadow", "%s: no shadows" % selector)
            self.assertNotRegex(body, r"(?<!repeating-)linear-gradient\((?!var\(--[\w-]+\) 0 0\))|(?:radial|conic)-gradient",
                                "%s: no gradient that reads as one" % selector)

    def test_type_comes_from_the_font_variables(self):
        for _, selector, body in self.rules:
            for value in re.findall(r"\bfont(?:-family)?:\s*([^;]+)", body):
                self.assertRegex(value, r'var\(--(?:sans|mono)\)|"Noto Sans Bengali"|^inherit', selector)

    def test_motion_runs_once_and_can_be_off(self):
        for outer, selector, body in self.rules:
            if ":hover" in selector:
                self.assertIn("(hover: hover) and (pointer: fine)", " ".join(outer), selector)
            self.assertNotRegex(body, r"\banimation[^;]*\binfinite\b", selector)
        self.assertTrue(any("prefers-reduced-motion: reduce" in " ".join(o) and s.startswith("*,") and "animation: none !important" in b
                            for o, s, b in self.rules), "reduced motion stops every animation")
        for path in PAGES:
            self.assertNotRegex(read(path), r"<(?:video|audio)[^>]*\sautoplay", path)

    def test_each_page_has_the_shared_parts(self):
        sitemap, llms = read("website/sitemap.xml"), read("website/llms.txt")
        ground = re.search(r"--ground: (#\w+);", self.css).group(1)
        for path in PAGES:
            page, url = read(path), SITE + path[len("website/"):].replace("index.html", "" if path == PAGES[0] else "index.html")
            for part in ('<link rel="canonical" href="%s">' % url, '<meta property="og:url" content="%s">' % url,
                         '<meta name="theme-color" content="%s">' % ground, "gtag/js?id=G-XY8P7ZVPV5", "data-stars></span>",
                         '<a class="skip" href="#main">',
                         "Claude and Claude Code are trademarks of Anthropic, Codex is a trademark of OpenAI, and OpenCode is a trademark of Anomaly. Monot is not affiliated with or endorsed by Anthropic, OpenAI or Anomaly."):
                self.assertIn(part, page, path)
            self.assertIn("<loc>%s</loc>" % url, sitemap, "website/sitemap.xml")
            card = "assets/og/%s.png" % ("home" if path == PAGES[0] else "docs-" + os.path.basename(path)[:-5])
            self.assertTrue(os.path.exists("website/" + card), "%s: make its share image %s" % (path, card))
            self.assertEqual([u.partition("?")[0] for u in set(re.findall(r'(?:og|twitter):image" content="([^"]*)"', page))], [SITE + card], path)

    def test_the_docs_pages_hold_the_same_nav_list_and_footer(self):
        llms, first = read("website/llms.txt"), None
        for path in DOCS:
            page, name = read(path), os.path.basename(path)
            self.assertIn("(%s)" % (SITE + "docs/" + name), llms, "website/llms.txt")
            lists = re.findall(r'<nav class="side".*?</nav>', page, re.S)
            self.assertEqual([re.findall(r'href="([^"]+)" aria-current="page"', one) for one in lists], [[name]] * 2, "%s: the current page in both lists" % path)
            links = [re.findall(r'<a href="([^"]+)"[^>]*>([^<]+)', one) for one in lists]
            self.assertEqual([sorted(href for href, _ in one) for one in links], [[os.path.basename(p) for p in DOCS]] * 2, path)
            parts = links + re.findall(r'<nav class="nav-links".*?</nav>|<details class="nav-menu".*?</details>|<footer.*?</footer>', page, re.S)
            first = first or parts
            self.assertEqual(parts, first, "%s differs from %s" % (path, DOCS[0]))

    def test_links_and_anchors_resolve(self):
        ids = {p: set(re.findall(r'\bid="([^"]+)"', read(p))) for p in PAGES}
        for path in PAGES:
            for link in re.findall(r'\s(?:href|src)="([^"]+)"', read(path)):
                if not re.match(r"[a-z]+:", link):
                    target, _, anchor = link.partition("#")
                    target = target.partition("?")[0]
                    target = os.path.normpath(os.path.join(os.path.dirname(path), target)) if target else path
                    self.assertTrue(os.path.exists(target), "%s: %s" % (path, link))
                    self.assertTrue(not anchor or target not in ids or anchor in ids[target], "%s: %s" % (path, link))

    def test_logos_are_unchanged_copies(self):
        for path in PAGES + ["README.md"]:
            self.assertNotRegex(read(path), r"monot-(?:wordmark|horizontal|stacked)", "%s: these files still draw the old name" % path)
        for name in ("monot-symbol.svg", "favicon.svg"):
            self.assertEqual(read("website/assets/" + name), read("assets/logo/" + name))


if __name__ == "__main__":
    unittest.main()
