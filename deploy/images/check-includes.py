#!/usr/bin/env python3
"""Checks that the Rust image builds have every file that the code reads at compile time.

    deploy/images/check-includes.py [--root DIR] [DOCKERFILE...]

Card OPS-7: run 27's main passed CI, but two images did not compile, because an
`include_bytes!` read a file under gallery/ and the Dockerfiles' build stages did not copy
gallery/. This check finds such a gap before an image build does.

For each Dockerfile (default: every `file:` of .github/workflows/images.yml), the stages that
run `cargo build -p NAME` are the Rust build stages. For each one:

1. the crates: NAME and every workspace crate it depends on through a path dependency
   ([dependencies] and [build-dependencies], also per target; never [dev-dependencies]);
2. the reads: every `include_str!("...")` and `include_bytes!("...")` in the .rs files under
   src/ of those crates and in their build.rs, except in test-only code: a file of a module
   declared under `#[cfg(test)]`, and an item (a module, a function, a constant, ...) under
   `#[cfg(test)]` or `#[cfg(all(test, ...))]`. Comments and string contents do not count;
3. each read must be a plain string literal (an argument such as `concat!(env!(...))` cannot be
   checked and is an error), resolve to a file in the repository, be copied by a COPY of that
   stage above the build (without --from) to the same place under the stage's WORKDIR, and not be left out of
   the build context by .dockerignore.

It prints one line per problem and exits 1 when there is one, 0 when there is none, and 2 on a
usage error or an unreadable input. It needs Python 3.11 or newer (tomllib) and nothing else.
"""

from __future__ import annotations

import argparse
import fnmatch
import glob
import os
import posixpath
import re
import shlex
import sys
import tomllib
from dataclasses import dataclass, field


class Unreadable(Exception):
    """An input that the check cannot read (exit 2)."""


# ------------------------------------------------------------------------------ Dockerfiles


@dataclass
class Copy:
    sources: list[str]
    dest: str
    workdir: str


@dataclass
class Build:
    """One RUN with `cargo build`: what it builds, where, and what the COPY lines above it brought."""

    packages: list[str]
    workdir: str
    copies: list[Copy]


@dataclass
class Stage:
    name: str
    workdir: str = "/"
    copies: list[Copy] = field(default_factory=list)
    builds: list[Build] = field(default_factory=list)


def dockerfile_lines(text: str) -> list[str]:
    """The instructions of a Dockerfile: continuation lines joined, comments removed."""
    out: list[str] = []
    cur = ""
    for raw in text.splitlines():
        line = raw.rstrip()
        if not cur and line.lstrip().startswith("#"):
            continue
        if cur and line.lstrip().startswith("#"):
            continue
        if line.endswith("\\"):
            cur += line[:-1] + " "
            continue
        cur += line
        if cur.strip():
            out.append(cur.strip())
        cur = ""
    if cur.strip():
        out.append(cur.strip())
    return out


def cargo_packages(run: str) -> list[str]:
    """The packages of every `cargo build` in a RUN command (-p NAME, --package NAME)."""
    try:
        words = shlex.split(run)
    except ValueError as e:
        raise Unreadable(f"cannot split the RUN line {run!r}: {e}") from e
    pkgs: list[str] = []
    i = 0
    while i < len(words):
        if words[i] == "cargo" and i + 1 < len(words) and words[i + 1] == "build":
            j = i + 2
            while j < len(words) and words[j] not in ("&&", ";", "||", "|"):
                w = words[j]
                if w in ("-p", "--package") and j + 1 < len(words):
                    pkgs.append(words[j + 1])
                    j += 2
                    continue
                if w.startswith("--package="):
                    pkgs.append(w.split("=", 1)[1])
                elif w.startswith("-p") and len(w) > 2:
                    pkgs.append(w[2:])
                j += 1
            i = j
            continue
        i += 1
    return pkgs


def parse_dockerfile(path: str) -> list[Stage]:
    with open(path, encoding="utf-8") as f:
        text = f.read()
    stages: list[Stage] = []
    for line in dockerfile_lines(text):
        word, _, rest = line.partition(" ")
        word = word.upper()
        rest = rest.strip()
        if word == "FROM":
            m = re.search(r"\s+AS\s+(\S+)\s*$", rest, re.IGNORECASE)
            stages.append(Stage(name=m.group(1) if m else str(len(stages))))
            continue
        if not stages:
            continue
        st = stages[-1]
        if word == "WORKDIR":
            st.workdir = posixpath.normpath(posixpath.join(st.workdir, rest))
        elif word in ("COPY", "ADD"):
            if rest.startswith("["):
                raise Unreadable(f"{path}: the JSON form of {word} is not supported: {line}")
            args = rest.split()
            flags = [a for a in args if a.startswith("--")]
            args = [a for a in args if not a.startswith("--")]
            if any(fl.startswith("--from") for fl in flags) or len(args) < 2:
                continue
            st.copies.append(Copy(sources=args[:-1], dest=args[-1], workdir=st.workdir))
        elif word == "RUN":
            pkgs = cargo_packages(rest)
            if pkgs:
                st.builds.append(Build(packages=pkgs, workdir=st.workdir, copies=list(st.copies)))
            elif re.search(r"(^|[\s;&|])cargo\s+build\b", rest):
                raise Unreadable(f"{path}: a `cargo build` without -p in stage {st.name}: {line}")
    return stages


def in_stage(copies: list[Copy], rel: str, root_in_image: str) -> bool:
    """Whether a COPY puts the repository file `rel` at `root_in_image`/`rel`."""
    want = posixpath.join(root_in_image, rel)
    for c in copies:
        dest = posixpath.join(c.workdir, c.dest)
        dest_is_dir = c.dest.endswith("/") or c.dest in (".", "./") or len(c.sources) > 1
        for src in c.sources:
            s = posixpath.normpath(src.lstrip("/")) if src not in (".", "./") else "."
            if any(ch in s for ch in "*?["):
                # A pattern source is not resolved here: it does not count as a copy.
                continue
            if s == ".":
                got = posixpath.join(posixpath.normpath(dest), rel)
            elif rel == s:
                got = posixpath.join(dest, posixpath.basename(s)) if dest_is_dir else dest
            elif rel.startswith(s + "/"):
                got = posixpath.join(posixpath.normpath(dest), rel[len(s) + 1 :])
            else:
                continue
            if posixpath.normpath(got) == want:
                return True
    return False


# ---------------------------------------------------------------------------- .dockerignore


def ignore_rules(root: str) -> list[tuple[bool, re.Pattern[str]]]:
    path = os.path.join(root, ".dockerignore")
    rules: list[tuple[bool, re.Pattern[str]]] = []
    if not os.path.exists(path):
        return rules
    with open(path, encoding="utf-8") as f:
        for raw in f:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            keep = line.startswith("!")
            pat = posixpath.normpath(line[1:].strip() if keep else line).lstrip("/")
            rx = ""
            i = 0
            while i < len(pat):
                if pat.startswith("**/", i):
                    rx += "(?:.*/)?"
                    i += 3
                elif pat.startswith("**", i):
                    rx += ".*"
                    i += 2
                elif pat[i] == "*":
                    rx += "[^/]*"
                    i += 1
                elif pat[i] == "?":
                    rx += "[^/]"
                    i += 1
                else:
                    rx += re.escape(pat[i])
                    i += 1
            rules.append((keep, re.compile(rx + r"\Z")))
    return rules


def ignored(rules: list[tuple[bool, re.Pattern[str]]], rel: str) -> bool:
    """Whether .dockerignore leaves `rel` (or a folder above it) out of the build context."""
    parts = rel.split("/")
    out = False
    for keep, rx in rules:
        for k in range(1, len(parts) + 1):
            if rx.match("/".join(parts[:k])):
                out = not keep
                break
    return out


# ------------------------------------------------------------------------------ the crates


def workspace(root: str) -> dict[str, tuple[str, list[str]]]:
    """name -> (crate folder relative to root, names of its non-dev path dependencies)."""
    with open(os.path.join(root, "Cargo.toml"), "rb") as f:
        top = tomllib.load(f)
    ws = top.get("workspace", {})
    shared = ws.get("dependencies", {})
    members: list[str] = []
    for m in ws.get("members", []):
        for d in sorted(glob.glob(os.path.join(root, m))):
            if os.path.exists(os.path.join(d, "Cargo.toml")):
                members.append(os.path.relpath(d, root).replace(os.sep, "/"))
    excluded = {posixpath.normpath(e) for e in ws.get("exclude", [])}
    crates: dict[str, tuple[str, list[str]]] = {}
    paths: dict[str, str] = {}
    raw: dict[str, dict] = {}
    for m in members:
        if m in excluded:
            continue
        with open(os.path.join(root, m, "Cargo.toml"), "rb") as f:
            man = tomllib.load(f)
        name = man.get("package", {}).get("name")
        if not name:
            continue
        paths[posixpath.normpath(m)] = name
        raw[name] = man
        crates[name] = (posixpath.normpath(m), [])

    def path_dep(base: str, key: str, spec) -> str | None:
        if not isinstance(spec, dict):
            return None
        if spec.get("workspace"):
            s = shared.get(spec.get("package", key), shared.get(key))
            if isinstance(s, dict) and "path" in s:
                return paths.get(posixpath.normpath(s["path"]))
            return None
        if "path" in spec:
            return paths.get(posixpath.normpath(posixpath.join(base, spec["path"])))
        return None

    for name, man in raw.items():
        base = crates[name][0]
        tables = [man.get("dependencies", {}), man.get("build-dependencies", {})]
        for t in man.get("target", {}).values():
            tables += [t.get("dependencies", {}), t.get("build-dependencies", {})]
        deps: list[str] = []
        for table in tables:
            for key, spec in table.items():
                dep = path_dep(base, key, spec)
                if dep:
                    deps.append(dep)
        crates[name] = (base, deps)
    return crates


def closure(crates: dict[str, tuple[str, list[str]]], names: list[str]) -> list[str]:
    seen: list[str] = []
    todo = list(names)
    while todo:
        n = todo.pop()
        if n in seen:
            continue
        if n not in crates:
            raise Unreadable(f"no workspace crate {n!r}")
        seen.append(n)
        todo.extend(crates[n][1])
    return sorted(seen)


# --------------------------------------------------------------------------- the Rust code


def mask(text: str) -> str:
    """The text with comments and the contents of string and char literals as spaces (same
    length and line breaks), so braces and attributes in them do not count."""
    out = list(text)
    i, n = 0, len(text)

    def blank(a: int, b: int) -> None:
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    while i < n:
        c = text[i]
        if text.startswith("//", i):
            j = text.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
        elif text.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif text.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(i, j)
            i = j
        elif (m := re.match(r'b?r(#*)"', text[i:])) and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")):
            end = '"' + m.group(1)
            j = text.find(end, i + m.end())
            j = n if j < 0 else j + len(end)
            blank(i + m.end(), j - len(end))
            i = j
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            blank(i + 1, j)
            i = j + 1
        elif c == "'":
            m = re.match(r"'(\\(x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'", text[i:])
            if m:
                blank(i + 1, i + m.end() - 1)
                i += m.end()
            else:
                i += 1
        else:
            i += 1
    return "".join(out)


TEST_ATTR = re.compile(r"#\[\s*cfg\s*\(\s*(test|all\s*\(\s*test\b[^\]]*\))\s*\)\s*\]")
ATTR = re.compile(r"\s*#\[[^\]]*\]")
INCLUDE = re.compile(r"\binclude_(str|bytes)\s*!\s*\(")
LITERAL = re.compile(r'\s*(?:"((?:[^"\\]|\\.)*)"|r(#*)"(.*?)"\2)\s*,?\s*\)', re.DOTALL)


def item_end(masked: str, start: int) -> int:
    """The end of the item that starts at `start` (after its attributes): its first `;` or its
    `{ ... }` block at depth 0."""
    depth = 0
    i = start
    while i < len(masked):
        c = masked[i]
        if c in "([":
            depth += 1
        elif c in ")]":
            depth -= 1
        elif c == ";" and depth == 0:
            return i + 1
        elif c == "{" and depth == 0:
            b = 0
            while i < len(masked):
                if masked[i] == "{":
                    b += 1
                elif masked[i] == "}":
                    b -= 1
                    if b == 0:
                        return i + 1
                i += 1
            return len(masked)
        i += 1
    return len(masked)


def test_spans(masked: str) -> tuple[list[tuple[int, int]], list[str]]:
    """The test-only spans of a file, and the names of modules declared there as `mod NAME;`
    under #[cfg(test)] (their files are test-only too)."""
    spans: list[tuple[int, int]] = []
    mods: list[str] = []
    for m in TEST_ATTR.finditer(masked):
        start = m.end()
        while (a := ATTR.match(masked, start)) is not None:
            start = a.end()
        end = item_end(masked, start)
        spans.append((m.start(), end))
        d = re.match(r"\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*;", masked[start:end])
        if d:
            mods.append(d.group(1))
    return spans, mods


@dataclass
class Read:
    file: str
    line: int
    target: str | None
    problem: str | None = None


def module_dir(path: str) -> str:
    base = os.path.basename(path)
    d = os.path.dirname(path)
    if base in ("lib.rs", "main.rs", "mod.rs", "build.rs"):
        return d
    return os.path.join(d, base[:-3])


def crate_reads(root: str, crate_dir: str) -> list[Read]:
    reads: list[Read] = []
    src = os.path.join(root, crate_dir, "src")
    files: list[str] = []
    for d, _, names in os.walk(src):
        files += [os.path.join(d, n) for n in names if n.endswith(".rs")]
    build = os.path.join(root, crate_dir, "build.rs")
    if os.path.exists(build):
        files.append(build)
    test_only: set[str] = set()
    test_dirs: list[str] = []
    texts: dict[str, str] = {}
    spans_of: dict[str, list[tuple[int, int]]] = {}
    for p in sorted(files):
        with open(p, encoding="utf-8") as f:
            texts[p] = f.read()
        masked = mask(texts[p])
        spans, mods = test_spans(masked)
        spans_of[p] = spans
        for name in mods:
            md = module_dir(p)
            test_only.add(os.path.join(md, name + ".rs"))
            test_only.add(os.path.join(md, name, "mod.rs"))
            test_dirs.append(os.path.join(md, name) + os.sep)
    for p in sorted(files):
        if p in test_only or any(p.startswith(t) for t in test_dirs):
            continue
        text = texts[p]
        masked = mask(text)
        rel_file = os.path.relpath(p, root).replace(os.sep, "/")
        for m in INCLUDE.finditer(masked):
            if any(a <= m.start() < b for a, b in spans_of[p]):
                continue
            line = text.count("\n", 0, m.start()) + 1
            lit = LITERAL.match(text, m.end())
            if not lit:
                reads.append(Read(rel_file, line, None, "the argument is not a plain string literal"))
                continue
            value = lit.group(1) if lit.group(1) is not None else lit.group(3)
            if lit.group(1) is not None and "\\" in value:
                reads.append(Read(rel_file, line, None, "the path has an escape sequence"))
                continue
            target = os.path.normpath(os.path.join(os.path.dirname(p), value))
            rel = os.path.relpath(target, root).replace(os.sep, "/")
            if rel.startswith("../") or rel == "..":
                reads.append(Read(rel_file, line, rel, "the path is outside the repository"))
            elif not os.path.isfile(target):
                reads.append(Read(rel_file, line, rel, "no such file in the repository"))
            else:
                reads.append(Read(rel_file, line, rel))
    return reads


# ---------------------------------------------------------------------------------- main


def image_dockerfiles(root: str) -> list[str]:
    path = os.path.join(root, ".github", "workflows", "images.yml")
    with open(path, encoding="utf-8") as f:
        text = f.read()
    files: list[str] = []
    for m in re.finditer(r"\bfile:\s*([^\s,}]+)", text):
        v = m.group(1)
        if "${{" in v or v in files:
            continue
        files.append(v)
    if not files:
        raise Unreadable(f"{path}: no `file:` of a Dockerfile")
    return files


def check(root: str, dockerfiles: list[str]) -> tuple[list[str], int]:
    problems: list[str] = []
    crates = workspace(root)
    rules = ignore_rules(root)
    checked = 0
    for df in dockerfiles:
        stages = parse_dockerfile(os.path.join(root, df))
        for st, build in ((st, build) for st in stages for build in st.builds):
            names = closure(crates, build.packages)
            n = 0
            for name in names:
                for r in crate_reads(root, crates[name][0]):
                    n += 1
                    where = f"{df} (stage {st.name}, crate {name}): {r.file}:{r.line}"
                    if r.problem:
                        problems.append(f"{where}: {r.problem}" + (f" ({r.target})" if r.target else ""))
                    elif ignored(rules, r.target or ""):
                        problems.append(f"{where}: reads {r.target}, which .dockerignore leaves out of the build context")
                    elif not in_stage(build.copies, r.target or "", build.workdir):
                        problems.append(f"{where}: reads {r.target}, which no COPY of the stage puts at {posixpath.join(build.workdir, r.target or '')} before the build")
            checked += 1
            print(f"{df}: stage {st.name}, cargo build -p {' -p '.join(build.packages)}: {len(names)} crates, {n} compile-time reads")
    return problems, checked


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--root", default=None, help="the repository root (default: the folder above deploy/images)")
    ap.add_argument("dockerfiles", nargs="*", help="Dockerfiles relative to the root (default: those of images.yml)")
    a = ap.parse_args()
    root = os.path.abspath(a.root or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."))
    try:
        dockerfiles = a.dockerfiles or image_dockerfiles(root)
        problems, checked = check(root, dockerfiles)
    except (Unreadable, OSError, tomllib.TOMLDecodeError) as e:
        print(f"check-includes: {e}", file=sys.stderr)
        return 2
    if checked == 0:
        print("check-includes: no Rust build stage (cargo build -p NAME) in " + ", ".join(dockerfiles), file=sys.stderr)
        return 2
    for p in problems:
        print(f"FAIL  {p}")
    if problems:
        print(f"check-includes: {len(problems)} problem(s)", file=sys.stderr)
        return 1
    print("check-includes: every compile-time read of the Rust images is in their build stages")
    return 0


if __name__ == "__main__":
    sys.exit(main())
