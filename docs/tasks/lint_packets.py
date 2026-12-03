#!/usr/bin/env python3
"""Mechanical checks for the alpha task packets in docs/tasks (CONVENTIONS §0 rule 11).

Run from anywhere inside the repository:

    python -B -I docs/tasks/lint_packets.py [--base REF]

`--base` is the commit whose tree counts as "main" (default: `origin/main` when it exists,
otherwise `HEAD`). Standard library only. Prints one line per violation,
`<file>:<line>: [<check>] <message>`, and exits 1 when there is any; exits 0 otherwise.

Checks:
  rule9   a path that §3 lists as modified (or as a ripple hit) and that is not in the base tree
          names the packet that creates it ("created by Pn-n"), and that packet's §3 lists it as new.
  rule10a a Rust `pub enum|struct|type|trait <Name>` or TS `export type|enum|interface|const <Name>`
          is defined in at most one packet; a line marked as a re-export, a reuse or an extension
          of another packet's type is not a definition.
  deps    a crate path (`tracing::`, `serde::`, ...) used for a crate's code is a dependency of that
          crate on the base tree, or is added by this packet (§9 names it, §3 lists the Cargo.toml),
          or by a prerequisite named in §2.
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
import unicodedata

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parent.parent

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
}

# deps: crates checked. Values are the Cargo.toml dependency names.
CRATES = {
    "tracing": "tracing", "serde": "serde", "serde_json": "serde_json", "tempfile": "tempfile",
    "thiserror": "thiserror", "tokio": "tokio", "anyhow": "anyhow",
}

# deps: dependencies that a frozen packet adds in its implementation PR although its packet text does not
# list them with the Cargo.toml (so the text check cannot see them). Key: (crate dir, dependency) -> (packet, evidence).
KNOWN_DEPS = {
    ("crates/agentdock-policy", "serde"): ("P4-2", "#112 head a433957, crates/agentdock-policy/Cargo.toml"),
    ("crates/agentdock-policy", "serde_json"): ("P4-2", "#112 head a433957, crates/agentdock-policy/Cargo.toml"),
}

PKT_ID = r"P\d-\d+[a-z]?"
PATH_ROOTS = ("crates/", "src-tauri/", "src/", "docs/", ".github/", "scripts/")


# ---------------------------------------------------------------- helpers

def git(*args: str) -> str:
    return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True,
                          text=True, encoding="utf-8").stdout


def base_ref(arg: str | None) -> str:
    if arg:
        return arg
    try:
        git("rev-parse", "--verify", "--quiet", "origin/main")
        return "origin/main"
    except subprocess.CalledProcessError:
        return "HEAD"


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


class Packet:
    def __init__(self, path: pathlib.Path):
        self.path = path
        self.name = path.name
        self.id = re.match(r"(P\d-\d+)", path.name).group(1)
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

    def rel(self) -> str:
        return self.path.relative_to(ROOT).as_posix()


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


# ---------------------------------------------------------------- §3 parsing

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


def new_paths(p: Packet) -> set[str]:
    out = set()
    for kind, path, _, window in section3_paths(p):
        if kind == "new" or re.search(r"new if no earlier packet|created by the first", window):
            out.add(path)
    return out


def crate_relative(path: str, base: Base) -> bool:
    """`src/payload/approval.rs` written after a `crates/<x>/...` path means `crates/<x>/src/...`."""
    if not path.startswith(("src/", "tests/")):
        return False
    return any(f.startswith("crates/") and f.endswith("/" + path) for f in base.files)


# ---------------------------------------------------------------- checks

def check_rule9(packets, by_id, base, out):
    for p in packets:
        if p.frozen:
            continue
        for kind, path, off, window in section3_paths(p):
            if kind not in ("modified", "ripple"):
                continue
            if not path.startswith(PATH_ROOTS) or path.endswith("/"):
                continue
            if re.search(r"[<>*]|000N", path) or base.has(path) or crate_relative(path, base):
                continue
            if re.search(r"new if no earlier packet|created by the first|the first of them", window):
                continue
            m = re.search(r"created by ((?:%s)(?:\s*(?:,|or|and)\s*%s)*)" % (PKT_ID, PKT_ID), window)
            if not m:
                out.append((p, p.line_of(off), "rule9",
                            f"`{path}` is not on {base.ref} and names no creator (\"created by Pn-n\")"))
                continue
            ok = False
            for cid in expand_ids(m.group(1)):
                creator = by_id.get(re.match(r"P\d-\d+", cid).group(0))
                if creator and path in new_paths(creator):
                    ok = True
            if not ok:
                out.append((p, p.line_of(off), "rule9",
                            f"`{path}`: {m.group(1)} does not list it as new in its §3"))


DEF_RUST = re.compile(r"^\s*pub(?:\(crate\))?\s+(enum|struct|type|trait)\s+([A-Z][A-Za-z0-9_]*)")
DEF_TS = re.compile(r"^\s*export\s+(type|enum|interface|const)\s+([A-Za-z_][A-Za-z0-9_]*)")
# A line (or the 3 lines above it) that says the type belongs to another packet is not a definition:
# a re-export or reuse, an extension of another packet's struct, or a TS mirror of another packet's Rust type
# (rule 10 (a) checks mirrors with an IPC fixture or contract.test.ts).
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
            if not m:
                continue
            context = "\n".join(p.lines[max(0, i - 3):i + 1])
            if NOT_A_DEF.search(context):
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


def crate_of(path: str) -> str | None:
    m = re.match(r"(crates/[^/]+)/", path)
    if m:
        return m.group(1)
    if path.startswith("src-tauri/"):
        return "src-tauri"
    return None


def cargo_has(base: Base, crate_dir: str, dep: str) -> bool | None:
    toml = base.read(f"{crate_dir}/Cargo.toml")
    if toml is None:
        return None
    return re.search(r"(?m)^\s*%s\s*(=|\.)" % re.escape(dep), toml) is not None


def adds_dep(p: Packet, crate_dir: str, dep: str) -> bool:
    _, s3 = p.sec("3")
    _, s9 = p.sec("9")
    toml = f"{crate_dir}/Cargo.toml"
    if toml not in s3:
        return False
    for kind, path, _, window in section3_paths(p):
        if path == toml and re.search(r"\b%s\b" % re.escape(dep), window):
            return True
    return re.search(r"\b%s\b" % re.escape(dep), s9) is not None


def prerequisites(p: Packet) -> set[str]:
    _, s2 = p.sec("2")
    ids = set()
    for line in s2.split("\n"):
        if re.match(r"^\s*-\s*(?:%s\s*(?:prerequisites)?\s*:|Prerequisites)" % PKT_ID, line, re.I):
            body = line.split(":", 1)[1]
            ids.update(expand_ids(strip_parens(body)))
    return ids


def prerequisite_closure(p: Packet, by_id) -> set[str]:
    """Packet ids (without sub-letter) reachable through §2 prerequisites; a prerequisite's
    prerequisites are merged before this packet starts."""
    seen: set[str] = set()
    todo = [re.match(r"P\d-\d+", q).group(0) for q in prerequisites(p)]
    while todo:
        q = todo.pop()
        if q in seen or q == p.id:
            continue
        seen.add(q)
        if q in by_id:
            todo += [re.match(r"P\d-\d+", x).group(0) for x in prerequisites(by_id[q])]
    return seen


def check_deps(packets, by_id, base, out):
    tok = re.compile(r"\b(%s)(?:::|\b)" % "|".join(CRATES))
    for p in packets:
        if p.frozen:
            continue
        current = None
        in_fence = False
        for i, line in enumerate(p.lines):
            if line.strip().startswith("```"):
                in_fence = not in_fence
                current = None
                continue
            pm = re.search(r"(?://|#)\s*=*\s*((?:crates/[^/\s]+|src-tauri)/[^\s(]+)", line) if in_fence else None
            if pm:
                current = pm.group(1)
            found = [m for m in tok.finditer(line)
                     if line[m.end(1):m.end(1) + 2] == "::" or m.group(1) == "tempfile"]
            hits: dict[tuple[str, str], None] = {}
            for m in found:
                if in_fence:
                    target = current
                else:  # prose: the nearest crate path written before the crate name on the same line
                    paths = [t for t in re.finditer(r"`([^`]+)`", line[:m.start()]) if crate_of(t.group(1))]
                    target = paths[-1].group(1) if paths else None
                crate_dir = crate_of(target) if target else None
                if crate_dir:
                    hits[(crate_dir, m.group(1))] = None
            for crate_dir, name in hits:
                dep = CRATES[name]
                have = cargo_has(base, crate_dir, dep)
                if have is None or have:
                    continue
                if adds_dep(p, crate_dir, dep):
                    continue
                pre = prerequisite_closure(p, by_id)
                if any(adds_dep(by_id[q], crate_dir, dep) for q in pre if q in by_id):
                    continue
                known = KNOWN_DEPS.get((crate_dir, dep))
                if known and known[0] in pre:
                    continue
                out.append((p, i + 1, "deps",
                            f"`{name}::` used in {crate_dir}, which has no `{dep}` on {base.ref}; "
                            f"§9 + §3 `{crate_dir}/Cargo.toml` or a §2 prerequisite must add it"))


def check_graph(packets, by_id, out):
    readme = HERE / "README.md"
    text = readme.read_text(encoding="utf-8")
    lines = text.split("\n")
    m = re.search(r"```mermaid\n(.*?)```", text, re.S)
    first = text[:m.start()].count("\n") + 2
    edges = []
    for k, line in enumerate(m.group(1).split("\n")):
        e = re.match(r"\s*(\w+)(?:\[[^\]]*\])?\s*-->\s*(\w+)(?:\[[^\]]*\])?\s*$", line)
        if e:
            edges.append((e.group(1), e.group(2), first + k))
    nodes = {n for a, b, _ in edges for n in (a, b)}

    class R:  # README pseudo-packet for reporting
        pass
    rp = Packet.__new__(Packet)
    rp.path, rp.name = readme, readme.name

    # waves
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
            subs = [v for k, v in wave.items() if k.startswith(n)]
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
    for n in sorted(nodes):
        pid = re.match(r"P\d_\d+", n).group(0).replace("_", "-")
        p = by_id.get(pid)
        if p is None or p.frozen:
            continue
        sub = n[len(pid):]  # '' or 'a'/'b'
        prereq = sub_prerequisites(p, sub)
        if prereq is None:
            out.append((p, p.line_of(p.sections.get("2", (0, 0))[0]), "graph",
                        f"§2 gives no prerequisites for {n.replace('_', '-')}"))
            continue
        graph_in = {x.replace("_", "-") for x in incoming[n]}

        def matches(a: str, b: str) -> bool:  # a from one side, b from the other
            return a == b or (re.fullmatch(r"P\d-\d+", a) is not None and b.startswith(a) and
                              re.fullmatch(r"[a-z]", b[len(a):]) is not None)
        missing_in_graph = sorted(x for x in prereq if not any(matches(x, g) or matches(g, x) for g in graph_in))
        missing_in_s2 = sorted(g for g in graph_in if not any(matches(x, g) or matches(g, x) for x in prereq))
        sec_line = p.line_of(p.sections["2"][0])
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
            base_slug = slug(re.sub(r"[`*_]", "", m.group(1)) if False else m.group(1).replace("`", ""))
            n = seen.get(base_slug, 0)
            res.add(base_slug if n == 0 else f"{base_slug}-{n}")
            seen[base_slug] = n + 1
    return res


def check_links(out):
    for f in sorted(HERE.glob("*.md")):
        text = f.read_text(encoding="utf-8")
        rp = Packet.__new__(Packet)
        rp.path, rp.name = f, f.name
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


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--base")
    args = ap.parse_args()
    base = Base(base_ref(args.base))
    packets = [Packet(f) for f in sorted(HERE.glob("P*-*.md"))]
    by_id = {p.id: p for p in packets}
    out: list[tuple[Packet, int, str, str]] = []
    check_rule9(packets, by_id, base, out)
    check_rule10a(packets, out)
    check_deps(packets, by_id, base, out)
    check_graph(packets, by_id, out)
    check_links(out)
    for p, ln, rule, msg in out:
        print(f"{p.path.relative_to(ROOT).as_posix()}:{ln}: [{rule}] {msg}")
    counts: dict[str, int] = {}
    for _, _, rule, _ in out:
        counts[rule] = counts.get(rule, 0) + 1
    summary = ", ".join(f"{k} {v}" for k, v in sorted(counts.items())) or "none"
    print(f"lint_packets: base {base.ref}; {len(packets)} packets ({len(FROZEN)} frozen); "
          f"{len(out)} violation(s): {summary}; allow-listed definitions: {', '.join(sorted(DEFINITION_ALLOW)) or 'none'}")
    return 1 if out else 0


if __name__ == "__main__":
    sys.exit(main())
