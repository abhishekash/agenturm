#!/usr/bin/env python3
"""Delete remote branches whose work is already in the default branch.

Classification is deliberately conservative. A branch is deleted only when one
of these holds:

  pr-merged          a merged pull request's head commit is exactly the branch
                     tip, so the squash/merge commit carries all of it;
  ancestor           the tip is reachable from the default branch;
  patch-equivalent   every commit the branch has beyond the default branch is
                     already upstream by patch id (`git cherry` reports none
                     with a leading `+`).

Branches with an open pull request, the default branch, and anything that does
not match the rules above are kept. Deleted tips are first pushed to
`refs/backup/<date>/<branch>` so nothing becomes unreachable and the deletion
stays reversible; pass --no-backup to skip that.

Usage:
    scripts/prune_merged_branches.py                 # report only
    scripts/prune_merged_branches.py --apply         # delete merged branches
    scripts/prune_merged_branches.py --apply --no-backup
"""

from __future__ import annotations

import argparse
import datetime
import json
import subprocess
import sys
from dataclasses import dataclass

MERGED = "pr-merged"
ANCESTOR = "ancestor"
PATCH = "patch-equivalent"
DELETE_REASONS = {MERGED, ANCESTOR, PATCH}


def sh(*args: str) -> str:
    return subprocess.run(args, capture_output=True, text=True, check=True).stdout


def gh_json(*args: str) -> list[dict]:
    out = subprocess.run(("gh",) + args, capture_output=True, text=True)
    if out.returncode != 0:
        print(f"warning: gh {' '.join(args)} failed; continuing without PR data", file=sys.stderr)
        return []
    return json.loads(out.stdout or "[]")


@dataclass(frozen=True)
class Branch:
    name: str
    sha: str


def classify(
    branch: Branch,
    merged_heads: dict[str, str],
    open_heads: set[str],
    inspect_tip: callable,
) -> str:
    """Return a reason string, or 'keep:<why>' when the branch must survive."""
    if branch.name in open_heads:
        return "keep:open-pr"
    if merged_heads.get(branch.name) == branch.sha:
        return MERGED
    status = inspect_tip(branch.sha)
    if not status.has_commits:
        return ANCESTOR
    if not status.new_patches:
        return PATCH
    return "keep:unmerged"


@dataclass
class PatchStatus:
    has_commits: bool
    is_ancestor: bool
    new_patches: int


def inspect(sha: str, base: str) -> PatchStatus:
    ahead = sh("git", "rev-list", "--count", f"{base}..{sha}").strip()
    ancestor = subprocess.run(
        ("git", "merge-base", "--is-ancestor", sha, base)
    ).returncode == 0
    cherry = sh("git", "cherry", base, sha).splitlines()
    new = sum(1 for line in cherry if line.startswith("+"))
    return PatchStatus(has_commits=ahead != "0", is_ancestor=ancestor, new_patches=new)


def remote_heads(remote: str) -> list[Branch]:
    branches = []
    for line in sh("git", "ls-remote", "--heads", remote).splitlines():
        sha, ref = line.split("\t", 1)
        branches.append(Branch(ref.removeprefix("refs/heads/"), sha))
    return sorted(branches, key=lambda b: b.name)


def default_branch(remote: str) -> str:
    out = subprocess.run(
        ("git", "symbolic-ref", "--short", f"refs/remotes/{remote}/HEAD"),
        capture_output=True,
        text=True,
    )
    if out.returncode == 0 and out.stdout.strip():
        return out.stdout.strip().removeprefix(f"{remote}/")
    return "main"


def backup_ref_prefix(today: str) -> str:
    return f"refs/backup/{today}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--remote", default="origin")
    parser.add_argument("--apply", action="store_true", help="delete; default is a report")
    parser.add_argument("--no-backup", action="store_true", help="skip refs/backup mirrors")
    parser.add_argument("--base", default=None, help="base branch (default: remote HEAD)")
    args = parser.parse_args()

    remote = args.remote
    base_branch = args.base or default_branch(remote)
    subprocess.run(("git", "fetch", "--prune", "-q", remote), check=True)
    base = f"{remote}/{base_branch}"

    merged = gh_json(
        "pr", "list", "--state", "merged", "--limit", "2000",
        "--json", "headRefName,headRefOid,mergedAt",
    )
    merged_heads = {pr["headRefName"]: pr["headRefOid"] for pr in merged}
    open_heads = {
        pr["headRefName"]
        for pr in gh_json("pr", "list", "--state", "open", "--limit", "500",
                          "--json", "headRefName")
    }

    verdicts: list[tuple[Branch, str]] = []
    for branch in remote_heads(remote):
        if branch.name == base_branch:
            continue
        reason = classify(
            branch, merged_heads, open_heads,
            lambda sha: inspect(sha, base),
        )
        verdicts.append((branch, reason))

    doomed = [(b, r) for b, r in verdicts if r in DELETE_REASONS]
    kept = [(b, r) for b, r in verdicts if r not in DELETE_REASONS]

    print(f"{len(verdicts)} branches besides {base_branch}; "
          f"{len(doomed)} merged, {len(kept)} kept\n")
    for branch, reason in doomed:
        print(f"  delete  {branch.name:44s} {reason:18s} {branch.sha[:12]}")
    for branch, reason in kept:
        print(f"  keep    {branch.name:44s} {reason}")

    if not args.apply or not doomed:
        if not args.apply:
            print("\nDry run. Re-run with --apply to delete.")
        return 0

    today = datetime.date.today().isoformat()
    if not args.no_backup:
        refs = [f"+{b.sha}:{backup_ref_prefix(today)}/{b.name}" for b, _ in doomed]
        sh("git", "push", remote, *refs)
        print(f"\nArchived {len(refs)} tips under {backup_ref_prefix(today)}/")

    current = {b.name: b.sha for b in remote_heads(remote)}
    fresh = [(b, r) for b, r in doomed if current.get(b.name) == b.sha]
    moved = [b.name for b, _ in doomed if current.get(b.name) != b.sha]
    if moved:
        print("refused (advanced since classification): " + ", ".join(moved))
    if fresh:
        sh("git", "push", remote, "--delete", *[b.name for b, _ in fresh])
        print(f"Deleted {len(fresh)} branches.")
    subprocess.run(("git", "fetch", "--prune", "-q", remote), check=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
