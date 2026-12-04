"""Monot's secret scan (src/scan.rs) for eval/: the same gitleaks v8.30.1 rule file, read and run the same way, so
an excerpt is redacted before it goes to Jev or into a file. There is no monot subcommand that redacts text."""
import math
import os
import re

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CONFIG = os.path.join(ROOT, "third_party", "gitleaks", "gitleaks.toml")
NAMES = os.path.join(ROOT, "src", "scan_names.txt")


def strings(s):
    out = []
    while True:
        lit, basic = s.find("'''"), s.find('"')
        if lit >= 0 and (basic < 0 or lit < basic):
            delim, at = "'''", lit
        elif basic >= 0:
            delim, at = '"', basic
        else:
            return out
        body = s[at + len(delim):]
        end = body.find(delim)
        if end < 0:
            return out
        out.append(body[:end])
        s = body[end + len(delim):]


def tables(toml):
    out, lines = [("", {})], iter(toml.splitlines())
    for line in lines:
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and " = " not in line:
            out.append((line.strip("[]"), {}))
            continue
        if " = " not in line:
            continue
        key, value = line.split(" = ", 1)
        if value.startswith("[") and not value.endswith("]"):
            for l in lines:
                value += "\n" + l
                if l.strip() == "]":
                    break
        out[-1][1][key] = strings(value) if value.startswith(("[", "'", '"')) else [value]
    return out


def own_rules(names_file=NAMES):
    """Monot's own rules, not from gitleaks, as src/scan.rs builds them: gitleaks' generic-api-key rule takes only
    values made of [\w.=-]. A value that starts with $ is a reference and stays."""
    with open(names_file, encoding="utf-8") as fh:
        names = "(?:%s)" % "|".join(n.strip().replace("_", "[_-]") for n in fh if n.strip())
    value = lambda lead: (r"""(?:'([^'\n$][^'\n]{3,})'|\\?"([^"\\\n$][^"\\\n]{3,})\\?"|([^\s'"\\$;&|()<>%s][^\s'"\\;&|()<>]{3,}))""" % lead)
    return [("monot-named-secret", re.compile(r"(?i)\b[a-z0-9_-]*" + names + "=" + value(""))),
            ("monot-named-secret", re.compile(r"(?i)--[a-z0-9_-]*" + names + r"[ \t]+" + value("-"))),
            ("monot-url-password", re.compile(r"""[a-z][a-z0-9+.-]*://[^\s:/@'"\\]+:([^\s@/'"\\$][^\s@/'"\\]*)@"""))]


OWN = own_rules()


IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_.]*")


def code_not_secret(text, m, g):
    """A quote after NAME= that closes a quote opened before NAME (a grep pattern), or a bare identifier followed by
    , or ) (a keyword argument such as token=token,)."""
    line = text[text.rfind("\n", 0, m.start()) + 1:m.start()]
    if g == 1:
        return line.count("'") % 2 == 1
    if g == 2:
        escaped = line.count('\\"')
        return (escaped if text[m.start(2) - 2] == "\\" else line.count('"') - escaped) % 2 == 1
    word = IDENT.match(m.group(3))
    return bool(word) and (m.group(g) + text[m.end(g):m.end(g) + 1])[word.end():word.end() + 1] in (",", ")")


def own_hits(text):
    """(start, end, rule id) of each value that Monot's own rules redact."""
    hits = []
    for rid, rx in OWN:
        for m in rx.finditer(text):
            g = next(i for i in range(1, rx.groups + 1) if m.group(i) is not None)
            if rid != "monot-named-secret" or not code_not_secret(text, m, g):
                hits.append((m.start(g), m.end(g), rid))
    return hits

POSIX = {"alnum": "0-9A-Za-z", "alpha": "A-Za-z", "digit": "0-9", "lower": "a-z", "upper": "A-Z", "xdigit": "0-9A-Fa-f"}


def go_to_python(p):
    r"""src/scan.rs go_to_rust: ASCII \w \d \s, POSIX classes, a literal { that starts no repeat, \z as \Z, and a
    mid-pattern (?i) scoped to the rest of its group as Go scopes it."""
    out, i, cls, scoped = [], 0, False, [0]
    while i < len(p):
        ch = p[i]
        if ch == "\\" and i + 1 < len(p):
            nxt = p[i + 1]
            ascii = {("w", False): "[0-9A-Za-z_]", ("w", True): "0-9A-Za-z_", ("d", False): "[0-9]", ("d", True): "0-9",
                     ("s", False): r"[\t\n\f\r ]", ("s", True): r"\t\n\f\r ", ("z", False): r"\Z"}.get((nxt, cls))
            out.append(ascii or ch + nxt)
            i += 2
            continue
        if ch == "[" and cls and p[i + 1:i + 2] == ":":
            end = p.index(":]", i)
            out.append(POSIX[p[i + 2:end]])
            i = end + 2
            continue
        if ch == "[" and not cls:
            cls = True
            out.append("[")
            if p[i + 1:i + 2] == "^":
                out.append("^")
                i += 1
            if p[i + 1:i + 2] == "]":
                out.append(r"\]")
                i += 1
        elif ch == "]" and cls:
            cls = False
            out.append("]")
        elif not cls and p.startswith("(?i)", i) and i > 0:
            out.append("(?i:")
            scoped[-1] += 1
            i += 4
            continue
        elif ch == "(" and not cls:
            scoped.append(0)
            out.append(ch)
        elif ch == ")" and not cls:
            out.append(")" * scoped.pop() + ")")
        elif ch == "{" and not cls and not re.match(r"\{\d*,?\d*\}", p[i:]):
            out.append(r"\{")
        else:
            out.append(ch)
        i += 1
    return "".join(out) + ")" * scoped[0]


def compile_(p):
    return re.compile(go_to_python(p), re.ASCII)


def allow(t):
    one = lambda k: (t.get(k) or [""])[0]
    return dict(regexes=[compile_(r) for r in t.get("regexes", [])], stopwords=[w.lower() for w in t.get("stopwords", [])],
                target=one("regexTarget"), both=one("condition").lower() == "and", paths="paths" in t or "commits" in t)


def allowed(lists, secret, matched, line):
    low = secret.lower()
    for a in lists:
        target = matched if a["target"] == "match" else line if a["target"] == "line" else secret
        rx = any(r.search(target) for r in a["regexes"])
        sw = any(w in low for w in a["stopwords"])
        if not a["both"]:
            if rx or sw:
                return True
            continue
        checks = ([False] if a["paths"] else []) + ([rx] if a["regexes"] else []) + ([sw] if a["stopwords"] else [])
        if checks and all(checks):
            return True
    return False


def shannon(s):
    n = len(s)
    return -sum(c / n * math.log2(c / n) for c in (s.count(x) for x in set(s))) if n else 0.0


class Scanner:
    def __init__(self, config=CONFIG):
        with open(config, encoding="utf-8") as fh:
            parsed = tables(fh.read())
        rules, self.globals = [], []
        for header, t in parsed:
            if header == "rules":
                rules.append((t, []))
            elif header == "rules.allowlists" and rules:
                rules[-1][1].append(t)
            elif header == "allowlist":
                self.globals.append(allow(t))
        self.rules = []
        for t, allows in rules:
            if "path" in t or not t.get("regex") or "id" not in t:
                continue
            self.rules.append(dict(id=t["id"][0], re=compile_(t["regex"][0]), group=int((t.get("secretGroup") or ["0"])[0]),
                                   entropy=float((t.get("entropy") or ["0"])[0]),
                                   keywords=[k.lower() for k in t.get("keywords", [])], allow=[allow(a) for a in allows]))

    def hits(self, text):
        """(start, end, rule id) of each gitleaks rule's hit."""
        low, hits = text.lower(), []
        for r in self.rules:
            if r["keywords"] and not any(k in low for k in r["keywords"]):
                continue
            for m in r["re"].finditer(text):
                lead = len(m.group(0)) - len(m.group(0).lstrip("\n"))
                matched = m.group(0).strip("\n")
                start = text.rfind("\n", 0, m.start()) + 1
                end = text.find("\n", m.end())
                line = text[start:end if end >= 0 else len(text)]
                if not matched or "gitleaks:allow" in line:
                    continue
                groups = [g for g in m.groups() if g]
                secret = (m.group(r["group"]) or "") if r["group"] else (groups[0] if groups else matched)
                if r["entropy"] > 0 and shannon(secret) <= r["entropy"]:
                    continue
                if allowed(self.globals, secret, matched, line) or allowed(r["allow"], secret, matched, line):
                    continue
                hits.append((m.start() + lead, m.start() + lead + len(matched), r["id"]))
        return hits

    def redact(self, text):
        """The text with every secret replaced by [REDACTED:<rule-id>], and the ids of the rules that hit."""
        out, at, ids = [], 0, []
        for start, end, rid in sorted(self.hits(text) + own_hits(text)):
            if rid not in ids:
                ids.append(rid)
            if start >= at:
                out += [text[at:start], "[REDACTED:%s]" % rid]
            at = max(at, end)
        return "".join(out) + text[at:], ids

    def scrub(self, value):
        """Every string inside a JSON-like value, redacted."""
        if isinstance(value, str):
            return self.redact(value)[0]
        if isinstance(value, list):
            return [self.scrub(v) for v in value]
        if isinstance(value, dict):
            return {k: self.scrub(v) for k, v in value.items()}
        return value
