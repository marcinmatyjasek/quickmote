"""Manage Quickmote's shared numeric version. Requires Python 3.11+."""

import argparse
import base64
import json
import os
import re
import subprocess
import tomllib
from pathlib import Path

FILES = ("Cargo.toml", "Cargo.lock")
LEVELS = ("patch", "minor", "major")


def version(manifest):
    workspace = tomllib.loads(manifest)["workspace"]
    value = workspace["package"]["version"]
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}", value):
        raise ValueError("Expected a numeric major.minor.patch workspace version")
    return value


def next_version(base, level):
    major, minor, patch = map(int, base.split("."))
    if level == "major":
        return f"{major + 1}.0.0"
    if level == "minor":
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def level_for(labels):
    levels = set(labels).intersection(LEVELS)
    if len(levels) > 1:
        raise ValueError("Choose only one of patch, minor or major")
    return levels.pop() if levels else "patch"


def updated(files, target):
    manifest, lock = (files[name] for name in FILES)
    current = version(manifest)
    workspace = tomllib.loads(manifest)["workspace"]
    members = {Path(path).name for path in workspace["members"]}
    # Only replace the workspace field and local packages. Keep dependency pins intact.
    manifest = re.sub(
        r'(\[workspace\.package\]\nversion = ")[^"]+"',
        rf'\g<1>{target}"',
        manifest,
        count=1,
    )
    if version(manifest) != target:
        raise ValueError("Expected version immediately below [workspace.package]")
    blocks = lock.split("[[package]]")
    found = set()
    for i, block in enumerate(blocks[1:], 1):
        package = tomllib.loads(block)
        name = package["name"]
        if "source" in package or name not in members:
            continue
        if package["version"] != current or name in found:
            raise ValueError(
                f"Inconsistent Cargo.lock version for {name}. Refresh it with Cargo."
            )
        found.add(name)
        blocks[i] = block.replace(f'version = "{current}"', f'version = "{target}"', 1)
        if tomllib.loads(blocks[i])["version"] != target:
            raise ValueError(f"Unable to update {name}")
    if not found or found != members:
        raise ValueError("Workspace members and Cargo.lock disagree")
    return dict(zip(FILES, (manifest, "[[package]]".join(blocks))))


def read_at(ref, name):
    return subprocess.check_output(["git", "show", f"{ref}:{name}"], text=True)


def prepare_pr(event, repo):
    """Run from trusted main only. Never check out or execute PR code."""
    pr = event["pull_request"]
    head = pr["head"]
    if (
        pr["base"]["repo"]["full_name"] != repo
        or pr["base"]["ref"] != "main"
        or head["repo"]["full_name"] != repo
        or head["ref"] == "main"
    ):
        raise ValueError("Only same-repository branches targeting main can be updated")
    level = level_for(label["name"] for label in pr["labels"])
    target = next_version(version(read_at(pr["base"]["sha"], FILES[0])), level)
    files = {name: read_at(head["sha"], name) for name in FILES}
    changes = updated(files, target)
    if files == changes:
        print(f"Already at {target}")
        return
    # Compare-and-swap prevents a delayed run from overwriting a contributor's push.
    mutation = """
    mutation($input: CreateCommitOnBranchInput!) {
      createCommitOnBranch(input: $input) { commit { url } }
    }"""
    data = {
        "branch": {"repositoryNameWithOwner": repo, "branchName": head["ref"]},
        "expectedHeadOid": head["sha"],
        "message": {"headline": f"chore: bump Quickmote to {target}"},
        "fileChanges": {
            "additions": [
                {"path": name, "contents": base64.b64encode(text.encode()).decode()}
                for name, text in changes.items()
            ]
        },
    }
    subprocess.run(
        ["gh", "api", "graphql", "--input", "-"],
        check=True,
        text=True,
        input=json.dumps({"query": mutation, "variables": {"input": data}}),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["bump", "check", "release", "prepare-pr"])
    parser.add_argument("level", nargs="?", choices=LEVELS, default="patch")
    parser.add_argument("--base", default="origin/main")
    args = parser.parse_args()
    if args.action == "prepare-pr":
        prepare_pr(
            json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text()),
            os.environ["GITHUB_REPOSITORY"],
        )
        return

    base = version(read_at(args.base, FILES[0]))
    files = {name: Path(name).read_text() for name in FILES}
    actual = version(files[FILES[0]])
    level = args.level
    if args.action == "check" and os.getenv("GITHUB_EVENT_NAME") == "pull_request":
        pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())[
            "pull_request"
        ]
        level = level_for(label["name"] for label in pr["labels"])
    target = next_version(base, level)
    if args.action == "release":
        if actual not in {next_version(base, bump) for bump in LEVELS}:
            raise ValueError(f"Invalid release transition from {base} to {actual}")
        target = actual
    changes = updated(files, target)
    if args.action == "bump":
        for name, text in changes.items():
            if files[name] != text:
                Path(name).write_text(text)
    elif changes != files:
        raise ValueError(
            f"Expected {target}, found {actual}. Run python3 scripts/version.py bump {level}"
        )
    print(target)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError) as error:
        raise SystemExit(str(error))
