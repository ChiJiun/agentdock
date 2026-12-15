#!/usr/bin/env python3
"""Mechanical checks for the alpha task packets in docs/tasks (CONVENTIONS §0 rule 11).

Run from anywhere inside the repository:

    python -B -I docs/tasks/lint_packets.py [--base REF]

`--base` is the commit whose tree counts as "main" (default: `origin/main` when it exists,
otherwise `HEAD`). Standard library only (Python 3.11+, `tomllib`). Prints one line per violation,
`<file>:<line>: [<check>] <message>`, and exits 1 when there is any; exits 0 otherwise. Warnings
(`<file>:<line>: [deps] warning: <message>`) are printed and counted but never change the exit
code. Input it cannot parse (a packet file name, a §2 prerequisite line without `:`, a README graph
node, a missing graph or wave table, a malformed `Crate deps used` line) is reported as
`lint_packets: error: ...` with exit 1, never a traceback.

Checks:
  rule9   a path that §3 lists as modified (or as a ripple hit) and that is not in the base tree
          names the packet that creates it ("created by Pn-n"); that packet's §3 lists it as new
          and it is a (transitive) §2 prerequisite of this packet.
  rule10a a Rust `pub enum|struct|type|trait <Name>` or TS `export type|enum|interface|const <Name>`
          is defined in at most one packet; a line that itself says it is a re-export, a reuse, an
          extension or a mirror of another packet's type is not a definition.
  deps    the §3 line `Crate deps used: <crate>: dep, +dep, dev:dep; <crate>: ...` is a planning
          reference (CONVENTIONS §0 rule 2 lets the implementer add a workspace path crate along an
          allowed edge, or a crate already in Cargo.lock). Violations: a third-party crate marked
          `+` that §9 does not name; one that rule 2 (b) does not cover (not in the base Cargo.lock,
          or a per-crate license exception in deny.toml) without a §9 line that names it and says
          `needs audit` (and not `no separate audit`); a `+agentdock-*` edge outside
          `ALLOWED_PATH_EDGES` (rule 2 (a)). Warnings only: a crate §3 changes that the line does not list; a declared
          dependency that is neither in that crate's Cargo.toml on the base (normal and dev
          compared separately), nor added here (`+`, with §3 listing the Cargo.toml), nor added
          by a transitive §2 prerequisite (`KNOWN_DEPS` for frozen ones); and the reverse scan
          (`agentdock_*::` paths and known crate names, `name::` or `` `name` ``, that the line
          does not list).
  graph   the README mermaid graph has no cycle, every edge goes to a later wave, and the incoming
          edges of each node equal the prerequisites in that packet's §2.
  links   every relative Markdown link and anchor in docs/tasks resolves.
"""
from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys
import tomllib
import unicodedata

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent


class LintError(Exception):
    """Input the script cannot interpret; reported without a traceback."""


# Packets that are merged on main or owned by an open implementation PR. They record what was
# (or is being) built and are not edited by planning PRs, so they are not checked as subjects;
# they still count as sources (creators, definitions, prerequisites) for the other packets.
FROZEN = {
    "P1-1": "merged", "P1-2": "merged", "P1-3": "merged",
    "P2-1": "merged", "P2-2": "merged", "P2-3": "merged", "P2-4": "merged", "P2-5": "merged",
    "P2-6": "merged", "P2-7": "merged",
    "P3-1": "merged", "P3-2": "merged", "P3-3": "merged", "P3-4": "merged", "P3-5": "merged",
    "P3-6": "merged", "P3-7": "merged", "P3-8": "merged",
    "P4-1": "merged", "P5-1": "merged",
    "P4-2": "open implementation PR #112",
    "P5-2": "open implementation PR #28",
    "P7-3": "open implementation PR #33",
    "P8-1": "P8-1a merged; P8-1b follows the merged packet text",
    "P8-2": "open implementation PR #27",
}

# rule10a: names that several packets may define, with the reason.
DEFINITION_ALLOW = {
    # Each Tauri command module has its own private error-to-IPC mapping; none is shared.
    "IpcError": "one per command module, never imported across modules",
    # P4-2: private Rust enum of the command tokenizer (agentdock-policy); P4-4: the approval card's IPC segment (card_text.rs, src/ipc/approvals.ts).
    "Segment": "two unrelated types in different crates and languages; neither is imported by the other",
}

# deps: dependencies that a frozen packet adds in its implementation PR (its packet text has no
# `Crate deps used` line). Key: (crate, dependency, kind) -> (packet, evidence).
KNOWN_DEPS = {
    ("agentdock-policy", "agentdock-core", "normal"): ("P4-2", "#112 head cdaa2b4, crates/agentdock-policy/Cargo.toml"),
    ("agentdock-policy", "base64", "normal"): ("P4-2", "#112 head cdaa2b4, crates/agentdock-policy/Cargo.toml"),
    ("agentdock-policy", "serde", "normal"): ("P4-2", "#112 head cdaa2b4, crates/agentdock-policy/Cargo.toml"),
    ("agentdock-policy", "serde_json", "normal"): ("P4-2", "#112 head cdaa2b4, crates/agentdock-policy/Cargo.toml"),
}

# deps reverse scan: external crate names always looked for, besides every dependency name in the
# base tree's Cargo.toml files (`known_crates`).
EXTRA_CRATES = {"tracing", "serde", "serde_json", "tempfile", "thiserror", "tokio", "uuid", "chrono",
                "sha2", "rand", "regex", "getrandom", "tokio-util"}
# A prose line that names a crate only to say it is not used carries this marker.
NO_DEP_MARK = "<!-- lint: not a dependency -->"
# rule 2 (a): path edges an implementer may add without stopping. CONVENTIONS §2 "Crate dependency
# direction" block, plus the desktop host and the orchestrator depending on any crate drawn below them.
_BELOW_ORCH = {"agentdock-store", "agentdock-acp", "agentdock-policy", "agentdock-integrations",
               "agentdock-core", "agentdock-process"}
ALLOWED_PATH_EDGES = (
    {("src-tauri", d) for d in _BELOW_ORCH | {"agentdock-orchestrator"}}
    | {("agentdock-orchestrator", d) for d in _BELOW_ORCH}
    | {(c, "agentdock-core") for c in ("agentdock-store", "agentdock-acp", "agentdock-policy", "agentdock-integrations")}
    | {("agentdock-acp", "agentdock-process"), ("agentdock-integrations", "agentdock-process"),
       ("agentdock-integrations", "agentdock-policy")}
)
NEEDS_AUDIT_RE = re.compile(r"needs\W{0,4}audit", re.I)
NO_AUDIT_RE = re.compile(r"no\W+(?:separate\W+)?audit", re.I)
DECL_RE = re.compile(r"^\s*(?:[-*]\s*)?Crate deps used:\s*(.*)$")

PKT_ID = r"P\d-\d+[a-z]?"
PATH_ROOTS = ("crates/", "src-tauri/", "src/", "docs/", ".github/", "scripts/")


# ---------------------------------------------------------------- helpers

def git(*args: str) -> str:
    try:
        return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True,
                              text=True, encoding="utf-8").stdout
    except (subprocess.CalledProcessError, OSError) as e:
        raise LintError(f"git {' '.join(args)} failed: {e}") from None


def base_ref(arg: str | None) -> str:
    if arg:
        return arg
    try:
        git("rev-parse", "--verify", "--quiet", "origin/main")
        return "origin/main"
    except LintError:
        return "HEAD"


def norm(name: str) -> str:
    return name.replace("_", "-")


class Base:
    def __init__(self, ref: str):
        self.ref = ref
        self.files = set(git("ls-tree", "-r", "--name-only", ref).split("\n"))
        self._cache: dict[str, str | None] = {}

    def has(self, path: str) -> bool:
        return path in self.files

    def read(self, path: str) -> str | None:
        if path not in self._cache:
            self._cache[path] = git("show", f"{self.ref}:{path}") if path in self.files else None
        return self._cache[path]

    def cargo_deps(self, crate_dir: str) -> dict[str, set[str]] | None:
        """{"normal": {...}, "dev": {...}, "build": {...}} with normalized names, target tables included."""
        text = self.read(f"{crate_dir}/Cargo.toml")
        if text is None:
            return None
        try:
            data = tomllib.loads(text)
        except tomllib.TOMLDecodeError as e:
            raise LintError(f"{crate_dir}/Cargo.toml on {self.ref} does not parse: {e}") from None
        out = {"normal": set(), "dev": set(), "build": set()}
        tables = [data] + list(data.get("target", {}).values())
        for t in tables:
            out["normal"] |= {norm(k) for k in t.get("dependencies", {})}
            out["dev"] |= {norm(k) for k in t.get("dev-dependencies", {})}
            out["build"] |= {norm(k) for k in t.get("build-dependencies", {})}
        return out

    def lock_names(self) -> set[str]:
        """Normalized package names in the base tree's Cargo.lock (empty when there is none)."""
        text = self.read("Cargo.lock")
        if text is None:
            return set()
        try:
            data = tomllib.loads(text)
        except tomllib.TOMLDecodeError as e:
            raise LintError(f"Cargo.lock on {self.ref} does not parse: {e}") from None
        return {norm(p["name"]) for p in data.get("package", []) if "name" in p}

    def license_exceptions(self) -> set[str]:
        """Crates that deny.toml lets through only with a per-crate license exception."""
        text = self.read("deny.toml")
        if text is None:
            return set()
        try:
            data = tomllib.loads(text)
        except tomllib.TOMLDecodeError as e:
            raise LintError(f"deny.toml on {self.ref} does not parse: {e}") from None
        return {norm(e["crate"]) for e in data.get("licenses", {}).get("exceptions", []) if "crate" in e}


class Packet:
    def __init__(self, path: pathlib.Path):
        self.path = path
        self.name = path.name
        m = re.match(r"(P\d-\d+)-[a-z0-9-]+\.md$", path.name)
        if not m:
            raise LintError(f"{path.name}: packet file names must look like `P<phase>-<n>-<slug>.md`")
        self.id = m.group(1)
        self.text = path.read_text(encoding="utf-8")
        self.lines = self.text.split("\n")
        self.sections: dict[str, tuple[int, int]] = {}
        heads = [(m.start(), m.group(1)) for m in re.finditer(r"^## (\d+)\.", self.text, re.M)]
        for i, (start, num) in enumerate(heads):
            end = heads[i + 1][0] if i + 1 < len(heads) else len(self.text)
            self.sections[num] = (start, end)

    @property
    def frozen(self) -> bool:
        return self.id in FROZEN

    def sec(self, num: str) -> tuple[int, str]:
        if num not in self.sections:
            return 0, ""
        a, b = self.sections[num]
        return a, self.text[a:b]

    def line_of(self, offset: int) -> int:
        return self.text.count("\n", 0, offset) + 1


class Doc:
    """A non-packet Markdown file, for reporting."""
    def __init__(self, path: pathlib.Path):
        self.path, self.name = path, path.name


def strip_parens(s: str) -> str:
    out, depth = [], 0
    for ch in s:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth = max(0, depth - 1)
        elif depth == 0:
            out.append(ch)
    return "".join(out)


def expand_ids(s: str) -> list[str]:
    """'P7-2a/b' -> P7-2a, P7-2b; 'P3-5' -> P3-5."""
    ids = []
    for m in re.finditer(r"(P\d-\d+)([a-z](?:/[a-z])*)?", s):
        if m.group(2):
            ids += [m.group(1) + x for x in m.group(2).split("/")]
        else:
            ids.append(m.group(1))
    return ids


def base_id(pid: str) -> str:
    return re.match(r"P\d-\d+", pid).group(0)


# ---------------------------------------------------------------- §2 / §3 parsing

PATH_RE = re.compile(r"`([A-Za-z0-9_.\-]+(?:/[A-Za-z0-9_.\-\[\]]+)+(?:\.[A-Za-z0-9]{1,6})?/?)`")
MARKER_RE = re.compile(r"^(?:[-*]\s*)?(?:\*\*)?(?:P\d-\d+[a-z]?\s+)?(new|modified|ripple|uses)\b", re.I | re.M)
CONNECTOR_RE = re.compile(r"^\s*(?:,|and|or|,\s*and|,\s*or)\s*$")


def section3_paths(p: Packet):
    """Yield (kind, path, offset, annotation_window) for every path token in §3."""
    start, sec = p.sec("3")
    if not sec:
        return
    markers = [(m.start(), m.group(1).lower()) for m in MARKER_RE.finditer(sec)]
    toks = list(PATH_RE.finditer(sec))
    for i, t in enumerate(toks):
        kind = None
        for pos, k in markers:
            if pos <= t.start():
                kind = k
        # annotation window: up to the next path, extended over "a, b and c (...)" groups
        j = i
        while True:
            nxt = toks[j + 1].start() if j + 1 < len(toks) else len(sec)
            between = sec[toks[j].end():nxt]
            if j + 1 < len(toks) and CONNECTOR_RE.match(between):
                j += 1
                continue
            window = sec[t.end():nxt]
            break
        before = sec[max(0, t.start() - 80):t.start()]
        if re.search(r"\bcreates?\b[^.;`]*$", before):  # "P2-8a creates `x`": created here
            kind = "new"
        yield kind, t.group(1), start + t.start(), window


SHARED_RE = r"new if no earlier packet|created by the first|the first of them"


def new_paths(p: Packet) -> set[str]:
    out = set()
    for kind, path, _, window in section3_paths(p):
        if kind == "new" or re.search(SHARED_RE, window):
            out.add(path)
    return out


def crate_relative(path: str, base: Base) -> bool:
    """`src/payload/approval.rs` written after a `crates/<x>/...` path means `crates/<x>/src/...`."""
    if not path.startswith(("src/", "tests/")):
        return False
    return any(f.startswith("crates/") and f.endswith("/" + path) for f in base.files)


def prerequisites(p: Packet) -> set[str]:
    _, s2 = p.sec("2")
    ids = set()
    for line in s2.split("\n"):
        if re.match(r"^\s*-\s*(?:%s\s*(?:prerequisites)?\s*:|Prerequisites)" % PKT_ID, line, re.I):
            if ":" not in line:
                raise LintError(f"{p.name}: §2 line {line.strip()!r} has no `:` before the packet list")
            body = line.split(":", 1)[1]
            ids.update(expand_ids(strip_parens(body)))
    return ids


def prerequisite_closure(p: Packet, by_id) -> set[str]:
    """Packet ids (without sub-letter) reachable through §2 prerequisites."""
    seen: set[str] = set()
    todo = [base_id(q) for q in prerequisites(p)]
    while todo:
        q = todo.pop()
        if q in seen or q == p.id:
            continue
        seen.add(q)
        if q in by_id:
            todo += [base_id(x) for x in prerequisites(by_id[q])]
    return seen


# ---------------------------------------------------------------- rule9

def check_rule9(packets, by_id, base, out):
    for p in packets:
        if p.frozen:
            continue
        closure = None
        for kind, path, off, window in section3_paths(p):
            if kind not in ("modified", "ripple"):
                continue
            if not path.startswith(PATH_ROOTS) or path.endswith("/"):
                continue
            if re.search(r"[<>*]|000N", path) or base.has(path) or crate_relative(path, base):
                continue
            if re.search(SHARED_RE, window):
                continue
            m = re.search(r"created by ((?:%s)(?:\s*(?:,|or|and)\s*%s)*)" % (PKT_ID, PKT_ID), window)
            if not m:
                out.append((p, p.line_of(off), "rule9",
                            f"`{path}` is not on {base.ref} and names no creator (\"created by Pn-n\")"))
                continue
            closure = closure if closure is not None else prerequisite_closure(p, by_id)
            ok, why = False, []
            for cid in expand_ids(m.group(1)):
                creator = by_id.get(base_id(cid))
                if not creator or path not in new_paths(creator):
                    why.append(f"{cid} does not list it as new in its §3")
                elif base_id(cid) not in closure:
                    why.append(f"{cid} is not a (transitive) §2 prerequisite of {p.id}")
                else:
                    ok = True
            if not ok:
                out.append((p, p.line_of(off), "rule9", f"`{path}`: " + "; ".join(why)))


# ---------------------------------------------------------------- rule10a

DEF_RUST = re.compile(r"^\s*pub(?:\(crate\))?\s+(enum|struct|type|trait)\s+([A-Z][A-Za-z0-9_]*)")
DEF_TS = re.compile(r"^\s*export\s+(type|enum|interface|const)\s+([A-Za-z_][A-Za-z0-9_]*)")
# The definition line itself must say that the type belongs to another packet for it not to count:
# a re-export or reuse, an extension of another packet's struct, or a TS mirror of another packet's
# Rust type (rule 10 (a) checks mirrors with an IPC fixture or contract.test.ts).
NOT_A_DEF = re.compile(r"re-?export|reuse[sd]?\b|\bextends? P\d|adds? (?:a |two |the |its )?fields? to P\d|"
                       r"defined (?:by|in) P\d|owned by P\d|unchanged from P\d|mirror(?:s|ed)? (?:of )?P\d", re.I)


def fences(p: Packet):
    """Yield (line_index, line, lang) for lines inside ``` fences."""
    inside, lang = False, ""
    for i, line in enumerate(p.lines):
        if line.strip().startswith("```"):
            if not inside:
                inside, lang = True, line.strip()[3:].strip()
            else:
                inside = False
            continue
        if inside:
            yield i, line, lang


def check_rule10a(packets, out):
    defs: dict[str, list[tuple[Packet, int]]] = {}
    for p in packets:
        for i, line, _ in fences(p):
            m = DEF_RUST.match(line) or DEF_TS.match(line)
            if not m or NOT_A_DEF.search(line):
                continue
            defs.setdefault(m.group(2), []).append((p, i + 1))
    for name, where in sorted(defs.items()):
        owners = {p.id for p, _ in where}
        if len(owners) < 2 or name in DEFINITION_ALLOW:
            continue
        if all(p.frozen for p, _ in where):
            continue
        listing = ", ".join(f"{p.name}:{ln}" for p, ln in where)
        for p, ln in where:
            if not p.frozen:
                out.append((p, ln, "rule10a", f"`{name}` is defined in {len(owners)} packets ({listing})"))


# ---------------------------------------------------------------- deps

def crate_of(path: str) -> str | None:
    """Crate key of a repository path: `agentdock-x` for crates/agentdock-x/..., `src-tauri`."""
    m = re.match(r"crates/([^/]+)/", path)
    if m:
        return m.group(1)
    if path.startswith("src-tauri/"):
        return "src-tauri"
    return None


def crate_dir(crate: str) -> str:
    return "src-tauri" if crate == "src-tauri" else f"crates/{crate}"


def parse_decl(p: Packet):
    """Return (line_no, {crate: {(dep, kind): added}}) or (None, None) when there is no line."""
    start, sec = p.sec("3")
    found = None
    for k, line in enumerate(sec.split("\n")):
        m = DECL_RE.match(line)
        if m:
            if found is not None:
                raise LintError(f"{p.name}: more than one `Crate deps used:` line in §3")
            found = (p.line_of(start) + k, m.group(1))
    if found is None:
        return None, None
    ln, body = found
    decl: dict[str, dict[tuple[str, str], bool]] = {}
    for part in [x for x in body.split(";") if x.strip()]:
        crate, sep, items = part.partition(":")
        if not sep:
            raise LintError(f"{p.name}:{ln}: `Crate deps used` part {part.strip()!r} has no `<crate>:`")
        deps = decl.setdefault(crate.strip(), {})
        for item in [x.strip() for x in items.split(",") if x.strip()]:
            if item == "none":
                continue
            m = re.fullmatch(r"(\+)?(dev:)?([A-Za-z0-9_-]+)", item)
            if not m:
                raise LintError(f"{p.name}:{ln}: `Crate deps used` item {item!r} is not `[+][dev:]name`")
            deps[(norm(m.group(3)), "dev" if m.group(2) else "normal")] = bool(m.group(1))
    return ln, decl


def touched_crates(p: Packet) -> dict[str, int]:
    """Crates whose files §3 creates or modifies (not "uses"), with the first line naming them."""
    res: dict[str, int] = {}
    for kind, path, off, _ in section3_paths(p):
        c = crate_of(path)
        if c and kind in ("new", "modified", "ripple", None):
            res.setdefault(c, p.line_of(off))
    return res


def known_crates(base: Base) -> set[str]:
    names = set(EXTRA_CRATES)
    for f in base.files:
        if f.endswith("Cargo.toml") and f != "Cargo.toml":
            d = base.cargo_deps(f[:-len("/Cargo.toml")])
            if d:
                for s in d.values():
                    names |= s
    return {n for n in names if not n.startswith("agentdock-")}


def declared_adds(p: Packet, crate: str, dep: str, kind: str) -> bool:
    if p.frozen:
        return False
    _, decl = parse_decl(p)
    if not decl:
        return False
    deps = decl.get(crate, {})
    return deps.get((dep, kind)) is True or (kind == "dev" and deps.get((dep, "normal")) is True)


def check_deps(packets, by_id, base, out, warn):
    """`out` gets the violations (rule 2 (b) audit gate), `warn` the planning-reference gaps."""
    names = known_crates(base)
    lock = base.lock_names()
    license_exc = base.license_exceptions()
    ext = "|".join(sorted((re.escape(n.replace("-", "_")) for n in names), key=len, reverse=True))
    use_re = re.compile(r"(?<![\w:-])(agentdock_\w+|%s)::" % ext)  # not `std::time::`, `crate::x::`
    tick_re = re.compile(r"`(%s)`" % "|".join(sorted((re.escape(n) for n in names | {n.replace("-", "_") for n in names}),
                                                        key=len, reverse=True)))
    for p in packets:
        if p.frozen:
            continue
        ln, decl = parse_decl(p)
        touched = touched_crates(p)
        sec9 = p.sec("9")[1]
        sec3 = p.sec("3")[1]
        if decl is None:
            if touched:
                warn.append((p, p.line_of(p.sections.get("3", (0, 0))[0]), "deps",
                             f"§3 has no `Crate deps used:` line but changes {', '.join(sorted(touched))}"))
            decl = {}
            ln = p.line_of(p.sections.get("3", (0, 0))[0])
        for c in sorted(touched):
            if c not in decl:
                warn.append((p, ln, "deps", f"`Crate deps used` does not list `{c}`, whose files §3 changes"))
        closure = prerequisite_closure(p, by_id)
        # forward: every declared dependency is justified
        for c, deps in decl.items():
            have = base.cargo_deps(crate_dir(c))
            if have is None:
                warn.append((p, ln, "deps", f"`{c}` is not a crate on {base.ref}"))
                continue
            for (dep, kind), added in sorted(deps.items()):
                label = f"{'dev:' if kind == 'dev' else ''}{dep}"
                if dep == c:
                    continue
                if added:
                    if f"{crate_dir(c)}/Cargo.toml" not in sec3:
                        warn.append((p, ln, "deps", f"`{c}: +{label}`: §3 does not list `{crate_dir(c)}/Cargo.toml`"))
                    if dep.startswith("agentdock-"):
                        if (c, dep) not in ALLOWED_PATH_EDGES:
                            out.append((p, ln, "deps", f"`{c}: +{label}`: the edge {c} → {dep} is not one CONVENTIONS §0 "
                                                       f"rule 2 (a) allows (§2 direction block; desktop and orchestrator "
                                                       f"may depend on any crate below them)"))
                        continue
                    name_re = re.compile(r"(?<![\w-])%s(?![\w-])" % re.escape(dep).replace("\\-", "[-_]"))
                    if not name_re.search(sec9):
                        out.append((p, ln, "deps", f"`{c}: +{label}`: §9 does not name `{dep}`"))
                    elif (dep not in lock or dep in license_exc) and not any(
                            name_re.search(l) and NEEDS_AUDIT_RE.search(l) and not NO_AUDIT_RE.search(l)
                            for l in sec9.split("\n")):
                        why = (f"needs a per-crate license exception in deny.toml" if dep in lock
                               else f"is not in Cargo.lock on {base.ref}")
                        out.append((p, ln, "deps", f"`{c}: +{label}`: `{dep}` {why}, so a §9 line names it and says "
                                                   f"**needs audit** (not `no separate audit`; CONVENTIONS §0 rule 2 (b), §4)"))
                    continue
                on_main = dep in have[kind] or (kind == "dev" and dep in have["normal"])
                if on_main:
                    continue
                by_pre = [q for q in sorted(closure) if q in by_id and declared_adds(by_id[q], c, dep, kind)]
                known_deps = {(norm(a), norm(b), k): v for (a, b, k), v in KNOWN_DEPS.items()}
                known = known_deps.get((c, dep, kind)) or (known_deps.get((c, dep, "normal")) if kind == "dev" else None)
                if by_pre or (known and known[0] in closure):
                    continue
                where = " (it is only a dev-dependency there)" if kind == "normal" and dep in have["dev"] else ""
                warn.append((p, ln, "deps", f"`{c}: {label}` is not in {crate_dir(c)}/Cargo.toml on {base.ref}{where}, "
                                           f"not added here (`+{label}`, §9 + §3 Cargo.toml) and not added by a §2 prerequisite"))
        # reverse: every use is declared
        all_declared = {dep for deps in decl.values() for dep, _ in deps} | set(decl)
        current, in_fence, decl_line = None, False, ln
        for i, line in enumerate(p.lines):
            if line.strip().startswith("```"):
                in_fence, current = not in_fence, None
                continue
            if i + 1 == decl_line or (not in_fence and NO_DEP_MARK in line):
                continue
            if in_fence:
                pm = re.search(r"(?://|#)\s*=*\s*((?:crates/[^/\s]+|src-tauri)/[^\s(]+)", line)
                if pm:
                    current = pm.group(1)
            uses = {norm(m.group(1)) for m in use_re.finditer(line)}
            if not in_fence:
                uses |= {norm(m.group(1)) for m in tick_re.finditer(line)}
            for dep in sorted(uses):
                target = crate_of(current) if in_fence and current else None
                if target:
                    deps = decl.get(target)
                    if deps is None:
                        warn.append((p, i + 1, "deps", f"`{dep}` used in `{target}` code, which `Crate deps used` does not list"))
                    elif dep != target and not any(d == dep and (k == "normal" or "/tests/" in current or "/benches/" in current)
                                                   for d, k in deps):
                        warn.append((p, i + 1, "deps", f"`{dep}` used in `{current}` but `Crate deps used` has no "
                                                      f"`{target}: {dep}`" + (" (only dev:)" if (dep, "dev") in deps else "")))
                elif dep not in all_declared:
                    warn.append((p, i + 1, "deps", f"`{dep}` is named here but `Crate deps used` does not list it "
                                                  f"(mark a line that says it is not used with `{NO_DEP_MARK}`)"))


# ---------------------------------------------------------------- graph

def check_graph(packets, by_id, out):
    readme = HERE / "README.md"
    text = readme.read_text(encoding="utf-8")
    rp = Doc(readme)
    m = re.search(r"```mermaid\n(.*?)```", text, re.S)
    if not m:
        raise LintError("README.md has no ```mermaid dependency graph")
    first = text[:m.start()].count("\n") + 2
    edges = []
    for k, line in enumerate(m.group(1).split("\n")):
        e = re.match(r"\s*(\w+)(?:\[[^\]]*\])?\s*-->\s*(\w+)(?:\[[^\]]*\])?\s*$", line)
        if e:
            for n in (e.group(1), e.group(2)):
                if not re.fullmatch(r"P\d_\d+[a-z]?", n):
                    raise LintError(f"README.md:{first + k}: graph node `{n}` is not `P<phase>_<n>[sub]`")
            edges.append((e.group(1), e.group(2), first + k))
    nodes = {n for a, b, _ in edges for n in (a, b)}

    # waves
    if "| Wave | Packets | Notes |" not in text:
        raise LintError("README.md has no `| Wave | Packets | Notes |` table")
    wave: dict[str, float] = {}
    sec = text.split("| Wave | Packets | Notes |", 1)[1].split("\n\n", 1)[0]
    for line in sec.split("\n"):
        w = re.match(r"\|\s*(\d+)([a-z]?)\s*\|([^|]*)\|", line)
        if w:
            num = int(w.group(1)) + ((ord(w.group(2)) - 96) / 10 if w.group(2) else 0)
            for pk in re.findall(PKT_ID, w.group(3)):
                wave.setdefault(pk.replace("-", "_"), num)
    for n in nodes:
        if n not in wave:
            subs = [v for k, v in wave.items() if re.fullmatch(re.escape(n) + "[a-z]", k)]
            if subs:
                wave[n] = min(subs)
            else:
                out.append((rp, first, "graph", f"node {n} has no wave"))
    # cycles
    adj: dict[str, list[str]] = {n: [] for n in nodes}
    for a, b, _ in edges:
        adj[a].append(b)
    state: dict[str, int] = {}

    def dfs(u, path):
        state[u] = 1
        for v in adj[u]:
            if state.get(v) == 1:
                out.append((rp, first, "graph", "cycle: " + " -> ".join(path + [v])))
            elif not state.get(v):
                dfs(v, path + [v])
        state[u] = 2
    for n in sorted(nodes):
        if not state.get(n):
            dfs(n, [n])
    for a, b, ln in edges:
        if a in wave and b in wave and not wave[a] < wave[b]:
            out.append((rp, ln, "graph", f"edge {a} --> {b} goes from wave {wave[a]:g} to wave {wave[b]:g}"))
    # incoming edges == §2 prerequisites
    incoming: dict[str, set[str]] = {n: set() for n in nodes}
    for a, b, _ in edges:
        incoming[b].add(a)

    def matches(a: str, b: str) -> bool:  # a from one side, b from the other
        return a == b or (re.fullmatch(r"P\d-\d+", a) is not None and b.startswith(a) and
                          re.fullmatch(r"[a-z]", b[len(a):]) is not None)
    for n in sorted(nodes):
        pid = re.match(r"P\d_\d+", n).group(0).replace("_", "-")
        p = by_id.get(pid)
        if p is None or p.frozen:
            continue
        if "2" not in p.sections:
            raise LintError(f"{p.name}: no `## 2.` section")
        sub = n[len(pid):]  # '' or 'a'/'b'
        prereq = sub_prerequisites(p, sub)
        sec_line = p.line_of(p.sections["2"][0])
        if prereq is None:
            out.append((p, sec_line, "graph", f"§2 gives no prerequisites for {n.replace('_', '-')}"))
            continue
        graph_in = {x.replace("_", "-") for x in incoming[n]}
        missing_in_graph = sorted(x for x in prereq if not any(matches(x, g) or matches(g, x) for g in graph_in))
        missing_in_s2 = sorted(g for g in graph_in if not any(matches(x, g) or matches(g, x) for x in prereq))
        for x in missing_in_graph:
            out.append((p, sec_line, "graph", f"§2 lists {x} for {n.replace('_', '-')}, README graph has no edge {x.replace('-', '_')} --> {n}"))
        for g in missing_in_s2:
            out.append((p, sec_line, "graph", f"README graph has {g.replace('-', '_')} --> {n}, §2 of {n.replace('_', '-')} does not list {g}"))


def sub_prerequisites(p: Packet, sub: str) -> set[str] | None:
    _, s2 = p.sec("2")
    general, specific = None, {}
    for line in s2.split("\n"):
        m = re.match(r"^\s*-\s*(%s)\s*(?:prerequisites)?\s*:(.*)$" % PKT_ID, line, re.I)
        if m:
            specific[m.group(1)] = set(expand_ids(strip_parens(first_sentence(m.group(2)))))
            continue
        m = re.match(r"^\s*-\s*Prerequisites\s*:(.*)$", line, re.I)
        if m:
            general = set(expand_ids(strip_parens(first_sentence(m.group(1)))))
    key = p.id + sub
    if key in specific:
        return specific[key] - {key}
    if general is not None:
        return general - {key}
    if not sub:  # a whole-packet node (no sub-letter) needs what any of its parts needs
        parts = [v for k, v in specific.items() if re.fullmatch(re.escape(p.id) + "[a-z]", k)]
        if parts:
            union = set().union(*parts)
            return {x for x in union if not x.startswith(p.id)}
    return None


def first_sentence(s: str) -> str:
    s2 = strip_parens(s)
    m = re.search(r"\.(\s|$)", s2)
    return s2[:m.start()] if m else s2


# ---------------------------------------------------------------- links

def slug(heading: str) -> str:
    h = heading.strip().lower()
    h = re.sub(r"<[^>]+>", "", h)
    out = []
    for ch in h:
        cat = unicodedata.category(ch)
        if ch in " -_" or cat[0] in "LN" or cat == "Mn":
            out.append(ch)
    return "".join(out).replace(" ", "-")


def anchors(path: pathlib.Path) -> set[str]:
    seen: dict[str, int] = {}
    res = set()
    in_fence = False
    for line in path.read_text(encoding="utf-8").split("\n"):
        if line.strip().startswith("```"):
            in_fence = not in_fence
            continue
        m = re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line) if not in_fence else None
        if m:
            base_slug = slug(m.group(1).replace("`", ""))
            n = seen.get(base_slug, 0)
            res.add(base_slug if n == 0 else f"{base_slug}-{n}")
            seen[base_slug] = n + 1
    return res


def check_links(out):
    for f in sorted(HERE.glob("*.md")):
        text = f.read_text(encoding="utf-8")
        rp = Doc(f)
        in_fence = False
        for ln, line in enumerate(text.split("\n"), 1):
            if line.strip().startswith("```"):
                in_fence = not in_fence
                continue
            if in_fence:
                continue
            for m in re.finditer(r"(?<!\!)\[[^\]]*\]\(([^)\s]+)\)", line):
                target = m.group(1)
                if re.match(r"[a-z]+:", target):
                    continue
                file_part, _, anchor = target.partition("#")
                dest = (f.parent / file_part).resolve() if file_part else f
                if not dest.exists():
                    out.append((rp, ln, "links", f"link target `{target}` does not exist"))
                    continue
                if anchor and dest.suffix == ".md" and anchor not in anchors(dest):
                    out.append((rp, ln, "links", f"anchor `#{anchor}` not found in {dest.name}"))


# ---------------------------------------------------------------- main

def run(args) -> int:
    base = Base(base_ref(args.base))
    packets = [Packet(f) for f in sorted(HERE.glob("P*-*.md"))]
    by_id = {p.id: p for p in packets}
    out: list = []
    warn: list = []
    check_rule9(packets, by_id, base, out)
    check_rule10a(packets, out)
    check_deps(packets, by_id, base, out, warn)
    check_graph(packets, by_id, out)
    check_links(out)
    for p, ln, rule, msg in out:
        print(f"{p.path.relative_to(ROOT).as_posix()}:{ln}: [{rule}] {msg}")
    for p, ln, rule, msg in warn:
        print(f"{p.path.relative_to(ROOT).as_posix()}:{ln}: [{rule}] warning: {msg}")
    counts: dict[str, int] = {}
    for _, _, rule, _ in out:
        counts[rule] = counts.get(rule, 0) + 1
    summary = ", ".join(f"{k} {v}" for k, v in sorted(counts.items())) or "none"
    print(f"lint_packets: base {base.ref}; {len(packets)} packets ({len(FROZEN)} frozen); "
          f"{len(out)} violation(s): {summary}; {len(warn)} warning(s); allow-listed definitions: {', '.join(sorted(DEFINITION_ALLOW)) or 'none'}")
    return 1 if out else 0


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--base")
    args = ap.parse_args()
    try:
        return run(args)
    except LintError as e:
        print(f"lint_packets: error: {e}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
