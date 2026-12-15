#!/usr/bin/env python3
"""Turn one session's hook events into a committable SDLC-signal test fixture.

Same rule as scripts/anonymize-transcript.py: PRESERVE SHAPE, REPLACE CONTENT.
A fixture is generated from an out-of-repo capture by this script, never copied
by hand, and carries a sibling .meta.json whose sha256 makes a hand-edit fail
(`sdlc_fixtures_carry_provenance` in the engine checks every fixture). The leak
guard admits a fixture only with that meta staged beside it.

ALLOWLISTS, NOT SCRUBBING. Every name that is kept is kept because it is on a
public list below; anything else is replaced by a synthetic token, so a private
skill, MCP server, slash command or file type cannot pass through.

  kept                                      replaced
  ----                                      --------
  ts (wall time), event_type                ids (renumbered), tool_use_ids (t1, ...)
  tool names on BUILTIN_TOOLS               other tools (ToolN; mcp__server__toolN)
  skills / slash commands with a public     other skills (skillN) and commands (/cmd)
    framework prefix (PUBLIC_PREFIXES)      prompt text and command arguments
  path segments in STRUCTURAL, and          every other path segment (nN); other
    extensions on EXTENSIONS                  extensions (bin)
  response_type / notification_type         other values (other)
    values derivation reads
  `openspec` verbs, and the submission      every other shell command (dropped)
    commands `git push`, `gh pr create`,
    `glab mr create` (arguments dropped)

What this does NOT keep: build and test commands. Run signals (build_ok,
test_fail, ...) depend on the command catalogue and are not reproduced from a
fixture this script writes. Phase boundaries, slices, prompts, markers and
spec/code edits are.

INPUT: one JSON object per line, produced by

  psql -At -c "SELECT json_build_object('id', id, 'ts', ts, 'event_type', event_type,
      'tool_name', tool_name, 'tool_use_id', tool_use_id,
      'command', payload->'tool_input'->>'command',
      'path', coalesce(payload->'tool_input'->>'file_path', payload->'tool_input'->>'notebook_path'),
      'skill', payload->'tool_input'->>'skill', 'prompt', payload->>'prompt',
      'response_type', payload->'tool_response'->>'type',
      'notification_type', payload->>'notification_type')
    FROM activity.assistant_events WHERE session_id = '<id>' ORDER BY ts, id"

kept outside the repository.

USAGE: anonymize-signal-events.py CAPTURE --repo-root PATH --case NAME --out FIXTURE.jsonl
Writes FIXTURE.jsonl and FIXTURE.meta.json.
"""

import argparse
import datetime
import hashlib
import json
import re

ANONYMISER_VERSION = "2"

BUILTIN_TOOLS = {
    "Agent", "AskUserQuestion", "Bash", "BashOutput", "Edit", "ExitPlanMode", "Glob",
    "Grep", "KillShell", "MultiEdit", "NotebookEdit", "Read", "Skill", "Task",
    "TodoWrite", "ToolSearch", "WebFetch", "WebSearch", "Write",
}
# Public framework namespaces (signals.rs stage table, framework.rs SIGNATURES).
PUBLIC_PREFIXES = ("openspec", "opsx:", "speckit", "bmad", "sensei")
# Segments derivation reads: framework, agent, plan and code folders, and the SDD
# artifact names (framework.rs SIGNATURES, signals.rs is_code / PLAN_DIRS).
STRUCTURAL = {
    "openspec", "changes", "specs", "spec", "src", "tests", "test", "scripts", "docs",
    "plan", "plans", "blueprints", ".sensei", ".claude", ".kiro", ".specify", "_bmad",
    "_bmad-output", ".bmad-core", "proposal.md", "design.md", "tasks.md", "spec.md",
}
EXTENSIONS = {
    "py", "md", "mdx", "rst", "adoc", "txt", "sh", "rs", "ts", "tsx", "js", "jsx",
    "svelte", "json", "yaml", "yml", "toml", "nix", "sql", "go", "java", "kt", "rb",
    "css", "html", "lock", "cfg", "ini", "ddl", "dbml",
}
RESPONSE_TYPES = {"create", "update"}
NOTIFICATION_TYPES = {"permission_prompt", "idle_prompt"}
OPENSPEC_VERBS = {
    "list", "new", "change", "show", "validate", "instructions", "apply", "status", "archive",
}
SUBMISSIONS = ("git push", "gh pr create", "glab mr create")
IDE_BLOCK = re.compile(r"^(\s*<ide_[a-z_]+>.*?</ide_[a-z_]+>\s*)+", re.S)


class Names:
    """Synthetic, stable names: the same input always maps to the same token."""

    def __init__(self, fmt):
        self.fmt, self.seen = fmt, {}

    def __call__(self, value):
        return self.seen.setdefault(value, self.fmt.format(len(self.seen) + 1))


def anonymise_path(path, root, segments):
    inside = path.startswith(root)
    parts = (path[len(root):] if inside else path).strip("/").split("/")
    out = []
    for i, seg in enumerate(parts):
        if seg in STRUCTURAL:
            out.append(seg)
            continue
        stem, dot, ext = seg.rpartition(".")
        if i == len(parts) - 1 and dot and stem:
            out.append(segments(stem) + "." + (ext if ext.lower() in EXTENSIONS else "bin"))
        else:
            out.append(segments(seg))
    return ("" if inside else "/tmp/") + "/".join(out)


def public(name):
    return name.lstrip("/").startswith(PUBLIC_PREFIXES)


def anonymise_prompt(prompt):
    ide = IDE_BLOCK.match(prompt)
    rest = (prompt[ide.end():] if ide else prompt).strip()
    head = "<ide_opened_file>a file</ide_opened_file>\n" if ide else ""
    word = rest.split(None, 1)[0] if rest else ""
    if re.fullmatch(r"/[A-Za-z0-9:._-]+", word):
        return head + (word if public(word) else "/cmd") + " x"
    if rest.startswith("<task-notification>"):
        return "<task-notification>x</task-notification>"
    return head + "prompt text"


def anonymise_command(command):
    kept = [s for s in SUBMISSIONS if s in command]
    first = command.split("\n", 1)[0]
    if first.startswith("openspec "):
        verbs = ["openspec"]
        for tok in first.split()[1:]:
            if tok not in OPENSPEC_VERBS:
                break
            verbs.append(tok)
        kept.insert(0, " ".join(verbs))
    return " && ".join(kept) or None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("capture")
    ap.add_argument("--repo-root", required=True)
    ap.add_argument("--case", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    root = args.repo_root.rstrip("/") + "/"
    tool_ids, segments = Names("t{}"), Names("n{}")
    tools, mcp_tools, skills = Names("Tool{}"), Names("mcp__server__tool{}"), Names("skill{}")
    lines = []
    with open(args.capture) as f:
        rows = [json.loads(line) for line in f if line.strip()]
    for n, e in enumerate(rows, 1):
        r = {"id": n, "ts": e["ts"], "event_type": e["event_type"]}
        tool = e.get("tool_name")
        if tool:
            if tool in BUILTIN_TOOLS:
                r["tool_name"] = tool
            else:
                r["tool_name"] = mcp_tools(tool) if tool.startswith("mcp__") else tools(tool)
        if e.get("tool_use_id"):
            r["tool_use_id"] = tool_ids(e["tool_use_id"])
        if e.get("path"):
            r["path"] = anonymise_path(e["path"], root, segments)
        if e.get("skill"):
            r["skill"] = e["skill"] if public(e["skill"]) else skills(e["skill"])
        for key, allowed in (("response_type", RESPONSE_TYPES),
                             ("notification_type", NOTIFICATION_TYPES)):
            if e.get(key):
                r[key] = e[key] if e[key] in allowed else "other"
        if e.get("command"):
            c = anonymise_command(e["command"])
            if c:
                r["command"] = c
        if e.get("prompt") is not None:
            r["prompt"] = anonymise_prompt(e["prompt"])
        lines.append(json.dumps(r))
    body = "\n".join(lines) + "\n"
    with open(args.out, "w") as f:
        f.write(body)
    meta = {
        "case": args.case,
        "anonymiser_version": ANONYMISER_VERSION,
        "generated": datetime.date.today().isoformat(),
        "events": len(rows),
        "fixture_sha256": hashlib.sha256(body.encode()).hexdigest(),
        "note": "Machine-generated by scripts/anonymize-signal-events.py. Timing, event "
        "types and allowlisted tool, skill and command names are real; paths, ids "
        "and text are synthetic. Do not hand-edit; regenerate.",
    }
    with open(args.out[: -len(".jsonl")] + ".meta.json", "w") as f:
        f.write(json.dumps(meta, indent=2) + "\n")


if __name__ == "__main__":
    main()
