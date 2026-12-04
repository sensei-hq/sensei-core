#!/usr/bin/env python3
"""Export one repository of the split (scripts/split/repos.toml) into a directory.

    scripts/split/export.py sensei DEST --core-tag core-v0.28.2

Copies every tracked file the repository owns (longest owner wins, as in check.py) and
the shared infrastructure it gets a copy of, then rewrites what crosses into the core:

- A crate manifest's path dependency on a core crate becomes `{ workspace = true }`,
  and the generated root `Cargo.toml` names each core crate once, as a git dependency
  on sensei-core at `--core-tag`. A manifest that is its own workspace (the desktop
  app's) names the git dependency directly.
- The root `Cargo.lock` is the monorepo's, trimmed by cargo to the repository's graph
  (pins kept); a copied workspace lockfile (the desktop app's) is settled the same way.
- The root `Cargo.toml`, `.gitignore` and `README.md` are written for the repository
  (`[generated]` in repos.toml); the rest of the generated set is the repository's to
  write once it stands alone.

A developer with a sensei-core checkout beside this one overrides the git dependency
with a `[patch]` in a parent directory's `.cargo/config.toml` (see the README written
here). Read-only on this checkout; DEST must not exist.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import posixpath
import re
import shutil
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "scripts/split/repos.toml"
# Per repository: files laid over the export (its Makefile, README, CLAUDE.md, …), with
# @KEY@ placeholders rendered; `gitignore` there is appended to the generated .gitignore.
TEMPLATES = ROOT / "scripts/split/templates"
HARD_RULES = TEMPLATES / "hard-rules.md"
PLACEHOLDER = re.compile(r"@([A-Z][A-Z_]+)@")
CORE_GIT = "https://github.com/sensei-hq/sensei-core.git"


def owner_of(path: str, owners: dict[str, str]) -> str | None:
    best = None
    for key, repo in owners.items():
        if path == key or path.startswith(key + "/"):
            if best is None or len(key) > len(best[0]):
                best = (key, repo)
    return best[1] if best else None


def load():
    m = tomllib.loads(MANIFEST.read_text())
    owners = {p: name for name, r in m["repos"].items() for p in r.get("paths", [])}
    return m, owners


def tracked() -> list[str]:
    out = subprocess.run(["git", "ls-files"], cwd=ROOT, check=True, capture_output=True, text=True)
    return [f for f in out.stdout.split("\n") if f]


def belongs(path: str, repo: str, m: dict, owners: dict[str, str]) -> bool:
    """A path is the repository's when it is shared with it or its longest owner is it."""
    shared = [p for p, repos in m.get("shared", {}).items() if repo in repos]
    return any(path == s or path.startswith(s + "/") for s in shared) or owner_of(path, owners) == repo


def files_for(repo: str, m: dict, owners: dict[str, str]) -> list[str]:
    return [f for f in tracked() if belongs(f, repo, m, owners)]


def crate_name(manifest: pathlib.Path) -> str | None:
    data = tomllib.loads(manifest.read_text())
    return data.get("package", {}).get("name")


def core_crates(m: dict) -> dict[str, str]:
    """Core crate name -> its path in the monorepo."""
    names = {}
    for p in m["repos"]["core"]["paths"]:
        cargo = ROOT / p / "Cargo.toml"
        if p.startswith("crates/") and cargo.exists():
            names[crate_name(cargo)] = p
    return names


DEP_LINE = re.compile(r'^(?P<name>[A-Za-z0-9_-]+)\s*=\s*\{(?P<body>.*)\}\s*$')


def rewrite_manifest(text: str, core: dict[str, str], own_workspace: bool, tag: str, git: str) -> str:
    """Point every path dependency on a core crate at the core repository."""
    out = []
    for line in text.split("\n"):
        m = DEP_LINE.match(line.strip())
        if m and m.group("name") in core and "path" in m.group("body"):
            rest = [p for p in split_fields(m.group("body")) if not p.startswith("path")]
            if own_workspace:
                head = [f'git = "{git}"', f'tag = "{tag}"']
            else:
                head = ["workspace = true"]
            indent = line[: len(line) - len(line.lstrip())]
            out.append(f'{indent}{m.group("name")} = {{ {", ".join(head + rest)} }}')
        else:
            out.append(line)
    return "\n".join(out)


def split_fields(body: str) -> list[str]:
    """`a = 1, b = [x, y]` -> ["a = 1", "b = [x, y]"] (commas inside brackets kept)."""
    fields, depth, cur = [], 0, ""
    for ch in body:
        if ch in "[{":
            depth += 1
        elif ch in "]}":
            depth -= 1
        if ch == "," and depth == 0:
            if cur.strip():
                fields.append(cur.strip())
            cur = ""
        else:
            cur += ch
    if cur.strip():
        fields.append(cur.strip())
    return fields


def root_cargo(repo_members: list[str], core: dict[str, str], tag: str, git: str) -> str:
    """The repository's workspace: its own members, the monorepo's shared dependency
    table, and every core crate as one git dependency at the tag."""
    text = (ROOT / "Cargo.toml").read_text()
    data = tomllib.loads(text)
    lines = ["[workspace]", "members = ["]
    lines += [f'    "{p}",' for p in repo_members]
    lines += ["]", 'resolver = "2"', ""]
    lines += [
        "# The core (sensei-hq/sensei-core, FSL-1.1-ALv2) at one tag. A developer with a core",
        "# checkout beside this one overrides it with a [patch] in a parent directory's",
        "# .cargo/config.toml (README).",
        "[workspace.dependencies]",
    ]
    deps = data["workspace"]["dependencies"]
    member_names = {crate_name(ROOT / p / "Cargo.toml") for p in repo_members}
    body = text.split("[workspace.dependencies]", 1)[1].split("\n[", 1)[0]
    for raw in body.strip("\n").split("\n"):
        m = DEP_LINE.match(raw.strip())
        name = m.group("name") if m else None
        if name in core:
            continue  # restated below as a git dependency
        if name in member_names:
            path = deps[name]["path"]
            lines.append(f'{name} = {{ path = "{path}" }}')
            continue
        lines.append(raw)
    for name in sorted(core):
        lines.append(f'{name} = {{ git = "{git}", tag = "{tag}" }}')
    rest = "\n[" + text.split("[workspace.dependencies]", 1)[1].split("\n[", 1)[1]
    return "\n".join(lines) + "\n" + rest


def self_test() -> int:
    fails = []

    def check(ok: bool, what: str) -> None:
        print(f"  {'ok  ' if ok else 'FAIL'}  {what}")
        if not ok:
            fails.append(what)

    vals = {"CORE_TAG": "core-v1.2.3", "SENSEI_REF": "v1.2.3"}
    check(render("tag @CORE_TAG@ ref @SENSEI_REF@", vals) == "tag core-v1.2.3 ref v1.2.3",
          "placeholders take the export's values")
    try:
        render("@NOPE@", vals)
        check(False, "an unknown placeholder stops the export")
    except ValueError:
        check(True, "an unknown placeholder stops the export")
    check(render("user@example.com @ 2", vals) == "user@example.com @ 2",
          "an @ that is no placeholder is left alone")

    ignore = gitignore("target\n", None)
    check(".core\n" in ignore and ".core/" not in ignore,
          "the core checkout is ignored as a link too (no trailing slash)")
    check(gitignore("target\n", "\n.shell\n").rstrip().endswith(".shell"),
          "a repository's own ignores are appended")
    mine = {"crates/engine/src/a.rs"}
    tsv = "file\trule\n# a note\ncrates/engine/src/a.rs\tR1\napp/src/b.ts\tT3\n"
    check(narrow_tsv(tsv, mine) == "file\trule\n# a note\ncrates/engine/src/a.rs\tR1\n",
          "a shared allowlist keeps its header, its notes and this repository's rows")
    base = {"R1": {"crates/engine/src/a.rs": 2, "crates/cli/src/m.rs": 3}, "T3": {"app/src/b.ts": 1}}
    check(narrow_baseline(base, mine) == {"R1": {"crates/engine/src/a.rs": 2}},
          "the fabrication baseline keeps this repository's cells; a rule left empty goes")
    def home(path: str) -> str | None:
        return "sensei-hq/sensei" if path.startswith(("tapdir", "docs/architecture/guide.md")) else None

    md = "see [g](../architecture/guide.md#tokens), [here](local.md), [web](https://x.y), [h](#top)"
    check(relink(md, "docs/design/a.md", home) ==
          "see [g](https://github.com/sensei-hq/sensei/blob/HEAD/docs/architecture/guide.md#tokens), "
          "[here](local.md), [web](https://x.y), [h](#top)",
          "a doc link into another repository becomes that repository's GitHub URL")
    check(relink("[tap](../../tapdir/)", "docs/prd/a.md", home) ==
          "[tap](https://github.com/sensei-hq/sensei/blob/HEAD/tapdir/)",
          "a link to a directory of another repository resolves too")

    check(edit("count = (6, 5)", {"file": "f", "from": "(6, 5)", "to": "(4, 4)"}) == "count = (4, 4)",
          "a cut edit replaces its text")
    try:
        edit("count = (4, 4)", {"file": "f", "from": "(6, 5)", "to": "(4, 4)"})
        check(False, "a cut edit whose text is gone stops the export")
    except ValueError:
        check(True, "a cut edit whose text is gone stops the export")
    try:
        edit("a a", {"file": "f", "from": "a", "to": "b"})
        check(False, "a cut edit that matches twice stops the export")
    except ValueError:
        check(True, "a cut edit that matches twice stops the export")
    check(lockfiles(["crates/a/Cargo.toml", "app/src-tauri/Cargo.lock", "app/src-tauri/Cargo.toml"], ["crates/a"])
          == ["Cargo.lock", "app/src-tauri/Cargo.lock"],
          "a repository with members gets the root lockfile; a copied workspace's lockfile is settled too")
    check(lockfiles(["dojo/package.json"], []) == [], "a repository without Rust has no lockfile")
    m = {"repos": {"core": {"paths": ["docs"]}, "relay": {"paths": ["docs/relay"]}},
         "shared": {"scripts/_lib.py": ["core", "relay"]}}
    own = {"docs": "core", "docs/relay": "relay"}
    check(belongs("docs/a.md", "core", m, own) and not belongs("docs/relay/plan.md", "core", m, own),
          "a path belongs to its longest owner")
    check(belongs("scripts/_lib.py", "relay", m, own), "a shared path belongs to each repository it is shared with")
    check(not belongs("website/index.html", "core", m, own), "a path nobody owns belongs nowhere")
    check(CORE_GIT.startswith("https://"), "the core is public: its default URL needs no key or agent")
    print(f"  {'all passed' if not fails else f'{len(fails)} failed'}")
    return 1 if fails else 0


def render(text: str, values: dict[str, str]) -> str:
    """Every @KEY@ replaced by its value; an unknown key is an error, not a leftover."""
    def sub(m: re.Match) -> str:
        if m.group(1) not in values:
            raise ValueError(f"no value for @{m.group(1)}@")
        return values[m.group(1)]
    return PLACEHOLDER.sub(sub, text)


def edit(text: str, e: dict) -> str:
    """A cut edit: `from` replaced by `to`, exactly once. Text that is gone or appears
    twice stops the export — the edit was written against a tree that has moved."""
    n = text.count(e["from"])
    if n != 1:
        raise ValueError(f"cut edit in {e['file']}: {e['from']!r} appears {n} times, not once")
    return text.replace(e["from"], e["to"], 1)


def apply_edits(dest: pathlib.Path, edits: list[dict]) -> int:
    for e in edits:
        path = dest / e["file"]
        path.write_text(edit(path.read_text(), e))
    return len(edits)


def lockfiles(files: list[str], members: list[str]) -> list[str]:
    """The lockfiles an export settles: the root one (seeded from the monorepo's) when the
    repository has workspace members, and every workspace lockfile it copies."""
    root = ["Cargo.lock"] if members else []
    return root + sorted(f for f in files if f.endswith("/Cargo.lock"))


def settle_locks(dest: pathlib.Path, locks: list[str]) -> None:
    """Let cargo trim each seeded lockfile to the repository's own graph, keeping the
    monorepo's pinned versions; a repository then commits a lockfile no build rewrites."""
    env = {**os.environ, "CARGO_NET_GIT_FETCH_WITH_CLI": "true"}
    for lock in locks:
        manifest = dest / pathlib.Path(lock).parent / "Cargo.toml"
        subprocess.run(["cargo", "metadata", "--format-version", "1", "--manifest-path", str(manifest)],
                       cwd=dest, env=env, check=True, stdout=subprocess.DEVNULL)


def gitignore(base: str, extra: str | None) -> str:
    """The monorepo's ignores, the core checkout (`.core`: a clone or a link), and the
    repository's own."""
    out = base.rstrip("\n") + "\n\n# The core checkout scripts/fetch-core.sh makes (or links).\n.core\n"
    return out + (extra if extra else "")


# Shared guard data keyed by file: each copy keeps only its repository's rows, or the
# guard reports every other repository's rows as stale.
NARROWED_TSV = ("scripts/fabrication-allow.tsv", "scripts/fabrication-known-masks.tsv", "scripts/doc-links-allow.tsv")
NARROWED_BASELINE = "scripts/fabrication-baseline.json"


def narrow_tsv(text: str, keep: set[str]) -> str:
    """The header line, comment and blank lines, and the rows whose first field is kept."""
    lines = text.split("\n")
    out = lines[:1]
    for line in lines[1:]:
        if not line.strip() or line.lstrip().startswith("#") or line.split("\t", 1)[0] in keep:
            out.append(line)
    return "\n".join(out)


def narrow_baseline(data: dict, keep: set[str]) -> dict:
    """{rule: {file: count}} with only kept files; a rule with none left is dropped."""
    out = {}
    for rule, cells in data.items():
        mine = {f: n for f, n in cells.items() if f in keep}
        if mine:
            out[rule] = mine
    return out


def narrow_shared(dest: pathlib.Path, files: list[str]) -> None:
    keep = set(files)
    for rel in NARROWED_TSV:
        if rel in keep:
            path = dest / rel
            path.write_text(narrow_tsv(path.read_text(), keep))
    if NARROWED_BASELINE in keep:
        path = dest / NARROWED_BASELINE
        data = narrow_baseline(json.loads(path.read_text()), keep)
        path.write_text(json.dumps(data, indent=1, sort_keys=True) + "\n")


MD_LINK = re.compile(r"(!?\[[^\]]*\]\()([^)\s]+)(\))")


def relink(text: str, md_path: str, home) -> str:
    """Point each relative link whose target `home` places in another repository (it
    returns that repository's `org/name`, else None) at the target on GitHub."""
    def sub(m: re.Match) -> str:
        url = m.group(2)
        if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", url) or url.startswith("#"):
            return m.group(0)
        target, hash_, anchor = url.partition("#")
        resolved = posixpath.normpath(posixpath.join(posixpath.dirname(md_path), target))
        repo = home(resolved)
        if not repo:
            return m.group(0)
        tail = "/" if target.endswith("/") else ""
        return f"{m.group(1)}https://github.com/{repo}/blob/HEAD/{resolved}{tail}{hash_}{anchor}{m.group(3)}"
    return MD_LINK.sub(sub, text)


def relink_docs(dest: pathlib.Path, repo: str, files: list[str], m: dict, owners: dict[str, str]) -> int:
    """relink every exported Markdown file; returns how many it changed."""
    shared = [p for p, repos in m.get("shared", {}).items() if repo in repos]

    def home(path: str) -> str | None:
        if any(path == s or path.startswith(s + "/") for s in shared):
            return None
        owner = owner_of(path, owners)
        return m["repos"][owner]["github"] if owner and owner != repo else None

    changed = 0
    for f in files:
        if f.endswith(".md") and (dest / f).is_file() and not (dest / f).is_symlink():
            text = (dest / f).read_text()
            new = relink(text, f, home)
            if new != text:
                (dest / f).write_text(new)
                changed += 1
    return changed


def overlay(repo: str, dest: pathlib.Path, values: dict[str, str]) -> list[str]:
    """Lay templates/<repo>/ over the export; returns the paths written."""
    src = TEMPLATES / repo
    written = []
    for f in sorted(p for p in src.rglob("*") if p.is_file()):
        rel = f.relative_to(src)
        if rel.as_posix() == "gitignore":
            continue
        out = dest / rel
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(render(f.read_text(), values))
        shutil.copymode(f, out)
        written.append(rel.as_posix())
    return written


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    ap = argparse.ArgumentParser()
    ap.add_argument("repo")
    ap.add_argument("dest", type=pathlib.Path)
    ap.add_argument("--core-tag", required=True)
    ap.add_argument("--core-git", default=CORE_GIT, help="the core's git URL (a file:// one for a dry run)")
    ap.add_argument("--sensei-ref", default="main", help="the sensei ref the dōjō pins (deps.env)")
    a = ap.parse_args()
    m, owners = load()
    if a.repo not in m["repos"]:
        print(f"export: no repository {a.repo!r} in {MANIFEST}", file=sys.stderr)
        return 2
    if a.dest.exists():
        print(f"export: {a.dest} exists; refusing to write into it", file=sys.stderr)
        return 2
    files = files_for(a.repo, m, owners)
    for f in files:
        src, dst = ROOT / f, a.dest / f
        dst.parent.mkdir(parents=True, exist_ok=True)
        if src.is_symlink():
            dst.symlink_to(src.readlink())
        else:
            shutil.copy2(src, dst)

    core = core_crates(m) if a.repo != "core" else {}
    members = sorted(
        str(pathlib.Path(f).parent) for f in files
        if f.startswith("crates/") and f.endswith("/Cargo.toml") and f.count("/") == 2
    )
    for f in files:
        if not f.endswith("Cargo.toml"):
            continue
        path = a.dest / f
        text = path.read_text()
        own_ws = text.lstrip().startswith("[workspace]")
        path.write_text(rewrite_manifest(text, core, own_ws, a.core_tag, a.core_git))
    if members:
        (a.dest / "Cargo.toml").write_text(root_cargo(members, core, a.core_tag, a.core_git))
        shutil.copy2(ROOT / "Cargo.lock", a.dest / "Cargo.lock")
    locks = lockfiles(files, members)
    settle_locks(a.dest, locks)
    narrow_shared(a.dest, files)
    edited = apply_edits(a.dest, m.get("edits", {}).get(a.repo, []))
    relinked = relink_docs(a.dest, a.repo, files, m, owners)
    extra = TEMPLATES / a.repo / "gitignore"
    (a.dest / ".gitignore").write_text(
        gitignore((ROOT / ".gitignore").read_text(), extra.read_text() if extra.exists() else None))
    values = {"CORE_TAG": a.core_tag, "SENSEI_REF": a.sensei_ref, "HARD_RULES": HARD_RULES.read_text().rstrip("\n")}
    written = overlay(a.repo, a.dest, values)
    print(f"export: {a.repo}: {len(files)} files -> {a.dest} (members: {', '.join(members) or 'none'})")
    print(f"export: {a.repo}: lockfiles settled: {', '.join(locks) or 'none'}")
    print(f"export: {a.repo}: {edited} cut edit(s) applied")
    print(f"export: {a.repo}: {relinked} doc(s) relinked to another repository's GitHub URL")
    print(f"export: {a.repo}: from templates: {', '.join(written) or 'none'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
