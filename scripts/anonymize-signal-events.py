#!/usr/bin/env python3
"""Turn one session's hook events into a committable SDLC-signal test fixture.

Same rule as scripts/anonymize-transcript.py: PRESERVE SHAPE, REPLACE CONTENT.
A fixture is generated from an out-of-repo capture by this script, never copied
by hand, and carries a sibling .meta.json whose sha256 makes a hand-edit fail
(the test that reads it checks).

What derivation reads, and what this keeps of it:

  kept (signals depend on it)          replaced
  ---------------------------          --------
  ts, event_type, tool_name            ids (renumbered), tool_use_ids (t1, t2, ...)
  skill names (catalogue identifiers)  every path segment that is not structural
  a typed prompt's command word        (the extension is kept); paths outside
  Write's response_type                the repository become /tmp/<synthetic>
  notification_type                    prompt text and command arguments
  `openspec` verbs                     every other shell command (dropped)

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

ANONYMISER_VERSION = "1"

# Segments that carry meaning for derivation (framework, plan and code folders,
# and the SDD artifact names), kept as they are.
STRUCTURAL = {
    "openspec", "changes", "specs", "spec", "src", "tests", "test", "scripts", "docs",
    "plan", "plans", "blueprints", "proposal.md", "design.md", "tasks.md", "spec.md",
}
OPENSPEC_VERBS = {
    "list", "new", "change", "show", "validate", "instructions", "apply", "status", "archive",
}
IDE_BLOCK = re.compile(r"^(\s*<ide_[a-z_]+>.*?</ide_[a-z_]+>\s*)+", re.S)


class Names:
    """Synthetic, stable names: the same input always maps to the same token."""

    def __init__(self, prefix):
        self.prefix, self.seen = prefix, {}

    def __call__(self, value):
        return self.seen.setdefault(value, f"{self.prefix}{len(self.seen) + 1}")


def anonymise_path(path, root, segments):
    if path.startswith(root):
        parts = path[len(root):].lstrip("/").split("/")
        prefix = ""
    else:
        parts, prefix = [path.rsplit("/", 1)[-1]], "/tmp/"
    out = []
    for i, seg in enumerate(parts):
        if seg in STRUCTURAL:
            out.append(seg)
            continue
        stem, dot, ext = seg.rpartition(".")
        last = i == len(parts) - 1
        out.append(segments(stem) + "." + ext if last and dot and stem else segments(seg))
    return prefix + "/".join(out)


def anonymise_prompt(prompt):
    ide = IDE_BLOCK.match(prompt)
    rest = prompt[ide.end():] if ide else prompt
    head = "<ide_opened_file>a file</ide_opened_file>\n" if ide else ""
    word = rest.strip().split(None, 1)[0] if rest.strip() else ""
    if re.fullmatch(r"/[A-Za-z0-9:._-]+", word):
        return head + word + " x"
    if rest.lstrip().startswith("<task-notification>"):
        return "<task-notification>x</task-notification>"
    return head + "prompt text"


def anonymise_command(command):
    first = command.split("\n", 1)[0]
    if not first.startswith("openspec "):
        return None
    verbs = []
    for tok in first.split()[1:]:
        if tok not in OPENSPEC_VERBS:
            break
        verbs.append(tok)
    return " ".join(["openspec"] + verbs)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("capture")
    ap.add_argument("--repo-root", required=True)
    ap.add_argument("--case", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    root = args.repo_root.rstrip("/") + "/"
    tool_ids, segments = Names("t"), Names("n")
    lines = []
    with open(args.capture) as f:
        rows = [json.loads(line) for line in f if line.strip()]
    for n, e in enumerate(rows, 1):
        r = {"id": n, "ts": e["ts"], "event_type": e["event_type"]}
        if e.get("tool_name"):
            r["tool_name"] = e["tool_name"]
        if e.get("tool_use_id"):
            r["tool_use_id"] = tool_ids(e["tool_use_id"])
        if e.get("path"):
            r["path"] = anonymise_path(e["path"], root, segments)
        for key in ("skill", "response_type", "notification_type"):
            if e.get(key):
                r[key] = e[key]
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
        "types, tool and skill names are real; paths, ids and text are synthetic. "
        "Do not hand-edit; regenerate.",
    }
    with open(args.out[: -len(".jsonl")] + ".meta.json", "w") as f:
        f.write(json.dumps(meta, indent=2) + "\n")


if __name__ == "__main__":
    main()
