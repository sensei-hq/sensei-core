#!/usr/bin/env python3
"""Rebuild one repository's history from the monorepo's (scripts/split/repos.toml).

    scripts/split/history.py core DEST --mailmap ~/.sensei/split.mailmap --redact ~/.sensei/split.redact

DEST (a new bare repository) gets every commit of `--ref` that touched a path the
repository owns — the same ownership export.py applies, so the history and the export
agree — with each commit's original author, date and message. Commits that touched
nothing of it are dropped; identities are rewritten by the mailmap, and the redaction
expressions are applied to every message and file version. Both stay outside the
repository: they name what they replace.

Read-only on this checkout; DEST must not exist. The export lands on top as the cut
commit (see the S9 cut runbook).
"""

from __future__ import annotations

import argparse
import importlib.util
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import export  # noqa: E402

FILTER_REPO = shutil.which("git-filter-repo")


def git_env() -> dict[str, str]:
    """The environment without GIT_* (a hook's GIT_DIR would point git elsewhere)."""
    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def filter_repo():
    """git-filter-repo, loaded as a library (it ships as a script, not a package)."""
    if not FILTER_REPO:
        raise SystemExit("history: git-filter-repo is not on PATH (brew install git-filter-repo)")
    spec = importlib.util.spec_from_loader("git_filter_repo", loader=None)
    mod = importlib.util.module_from_spec(spec)
    exec(compile(pathlib.Path(FILTER_REPO).read_text(), FILTER_REPO, "exec"), mod.__dict__)
    return mod


def rewrite(src: pathlib.Path, ref: str, dest: pathlib.Path, keep, mailmap: pathlib.Path,
            redact: pathlib.Path) -> None:
    """DEST: a bare clone of SRC's `ref` (as `develop`) holding only the paths `keep`
    accepts, identities rewritten by `mailmap`, and `redact`'s replacements (git
    filter-repo expressions) applied to every message and every file version;
    commits left empty are pruned."""
    if dest.exists():
        raise SystemExit(f"history: {dest} exists; refusing to write into it")
    env = git_env()
    subprocess.run(["git", "init", "-q", "--bare", "-b", "develop", str(dest)], env=env, check=True)
    subprocess.run(["git", "fetch", "-q", "--no-tags", str(src), f"{ref}:refs/heads/develop"],
                   cwd=dest, env=env, check=True)
    fr = filter_repo()
    args = fr.FilteringOptions.parse_args(
        ["--force", "--quiet", "--refs", "refs/heads/develop", "--mailmap", str(mailmap),
         "--replace-message", str(redact), "--replace-text", str(redact)])

    def filename(name: bytes) -> bytes | None:
        return name if keep(name.decode("utf-8", "surrogateescape")) else None

    cwd = os.getcwd()
    saved = dict(os.environ)
    try:
        os.chdir(dest)
        os.environ.clear()
        os.environ.update(env)
        fr.RepoFilter(args, filename_callback=filename).run()
    finally:
        os.chdir(cwd)
        os.environ.clear()
        os.environ.update(saved)


def self_test() -> int:
    fails = []

    def check(ok: bool, what: str) -> None:
        print(f"  {'ok  ' if ok else 'FAIL'}  {what}")
        if not ok:
            fails.append(what)

    with tempfile.TemporaryDirectory() as tmp:
        src, dest = pathlib.Path(tmp, "src"), pathlib.Path(tmp, "dest.git")
        src.mkdir()
        env = git_env()

        def git(*args: str, cwd: pathlib.Path = src, extra: dict | None = None) -> str:
            return subprocess.run(["git", *args], cwd=cwd, env={**env, **(extra or {})},
                                  check=True, capture_output=True, text=True).stdout

        git("init", "-q", "-b", "develop")
        when = {"GIT_AUTHOR_DATE": "2026-03-06T10:00:00", "GIT_COMMITTER_DATE": "2026-03-06T10:00:00"}
        who = {"GIT_AUTHOR_NAME": "Old Name", "GIT_AUTHOR_EMAIL": "old@corp.invalid",
               "GIT_COMMITTER_NAME": "Old Name", "GIT_COMMITTER_EMAIL": "old@corp.invalid"}
        (src / "keep").mkdir()
        digest = "f" * 20 + "zorpco" + "0" * 20
        (src / "keep/a.txt").write_text(f"a\nsee corp.example.invalid\nfor Zorpco, path /w/zorpco-api/x\n{digest}\n")
        git("add", "-A")
        git("commit", "-q", "-m", "first, against corp.example.invalid for ZORPCO", extra={**when, **who})
        (src / "drop").mkdir()
        (src / "drop/b.txt").write_text("b\n")
        git("add", "-A")
        git("commit", "-q", "-m", "only dropped paths", extra={**who})
        mailmap = pathlib.Path(tmp, "mailmap")
        mailmap.write_text("New Name <new@users.noreply.github.com> <old@corp.invalid>\n")

        redact = pathlib.Path(tmp, "redact")
        redact.write_text("literal:corp.example.invalid==>a team site\n")

        names = pathlib.Path(tmp, "names")
        names.write_text("# clients\nzorpco\n")

        rewrite(src, "develop", dest, lambda p: p.startswith("keep/"), mailmap, redact, names)
        log = git("log", "--format=%an <%ae> %ad %s", "--date=short", "develop", cwd=dest).splitlines()
        files = git("ls-tree", "-r", "--name-only", "develop", cwd=dest).split()
        check(files == ["keep/a.txt"], "only the repository's paths are in its history")
        check(git("show", "develop:keep/a.txt", cwd=dest) ==
              f"a\nsee a team site\nfor redacted, path /w/redacted-api/x\n{digest}\n",
              "redactions and private names are rewritten in every file version; a name inside a digest is not")
        check(log == ["New Name <new@users.noreply.github.com> 2026-03-06 first, against a team site for redacted"],
              "a commit keeps its date and message, takes the mailmap's identity; one touching nothing kept goes; the message is redacted")
    print(f"  {'all passed' if not fails else f'{len(fails)} failed'}")
    return 1 if fails else 0


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    ap = argparse.ArgumentParser()
    ap.add_argument("repo")
    ap.add_argument("dest", type=pathlib.Path)
    ap.add_argument("--ref", default="HEAD", help="the monorepo ref whose history is rebuilt")
    ap.add_argument("--mailmap", type=pathlib.Path, required=True, help="identities to rewrite (kept outside the repo)")
    ap.add_argument("--redact", type=pathlib.Path, required=True,
                    help="filter-repo replacement expressions for messages and contents (kept outside the repo)")
    a = ap.parse_args()
    m, owners = export.load()
    if a.repo not in m["repos"]:
        print(f"history: no repository {a.repo!r} in {export.MANIFEST}", file=sys.stderr)
        return 2
    rewrite(export.ROOT, a.ref, a.dest, lambda p: export.belongs(p, a.repo, m, owners), a.mailmap, a.redact)
    n = subprocess.run(["git", "rev-list", "--count", "develop"], cwd=a.dest, env=git_env(),
                       check=True, capture_output=True, text=True).stdout.strip()
    print(f"history: {a.repo}: {n} commits -> {a.dest} (develop)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
