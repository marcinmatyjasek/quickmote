"""Prepare unpublished Quickmote drafts from verified main pushes on this Mac."""

import datetime
import fcntl
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

import tomllib

REPO = "marcinmatyjasek/quickmote"
ORIGIN = f"https://github.com/{REPO}.git"
HOME = Path.home() / "Library/Application Support/QuickmoteRelease"
MAIN = "refs/remotes/origin/main"
FILES = ("Quickmote.dmg", "quickmote-amd64.deb", "SHA256SUMS")
NOTES = (
    "Locally verified macOS build and Ubuntu-tested Debian package for {sha}. "
    "The macOS image is ad hoc signed and has not been "
    "notarized. The Debian package is unsigned. Review signing and regenerate "
    "checksums before public distribution."
)


def log(message):
    print(
        datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        message,
        flush=True,
    )


def output(*args):
    return subprocess.check_output(args, text=True, timeout=90).strip()


def api(path):
    return json.loads(output("gh", "api", f"repos/{REPO}/{path}"))


def verified_run(sha):
    # The overall run can still be queued while the Ubuntu jobs have passed.
    runs = api(
        f"actions/workflows/release.yml/runs?branch=main&event=push&head_sha={sha}"
    )
    for run in runs["workflow_runs"]:
        if not (
            run["event"] == "push"
            and run["head_branch"] == "main"
            and run["path"] == ".github/workflows/release.yml"
            and run["head_sha"] == sha
            and run["repository"]["full_name"]
            == run["head_repository"]["full_name"]
            == REPO
        ):
            continue
        jobs = api(f"actions/runs/{run['id']}/jobs")["jobs"]
        if any(
            job["name"] == "verify / ci-check" and job["conclusion"] == "success"
            for job in jobs
        ):
            return str(run["id"])
    return None


def existing_release(tag, sha):
    pages = json.loads(
        output(
            "gh", "api", "--paginate", "--slurp", f"repos/{REPO}/releases?per_page=100"
        )
    )
    matches = [r for page in pages for r in page if r["tag_name"] == tag]
    refs = api(f"git/matching-refs/tags/{tag}")
    targets = [ref["object"]["sha"] for ref in refs if ref["ref"] == f"refs/tags/{tag}"]
    if not (matches or targets):
        return None
    if len(matches) != 1 or (targets and targets != [sha]):
        raise ValueError(f"{tag} has a conflicting tag or release. Review manually.")
    release = matches[0]
    if not release["draft"]:
        if targets != [sha]:
            raise ValueError(f"Cannot confirm the published tag for {tag}.")
        return release
    if release["target_commitish"] != sha:
        raise ValueError(f"{tag} already targets another commit.")
    return release


def digests(directory):
    if directory.is_symlink():
        raise ValueError("Unexpected package directory link")
    result = {}
    for name in FILES:
        path = directory / name
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            raise ValueError(f"Missing or invalid package file {name}")
        with path.open("rb") as stream:
            result[name] = hashlib.file_digest(stream, "sha256").hexdigest()
    expected = "".join(f"{result[name]}  {name}\n" for name in FILES[:2])
    if (directory / "SHA256SUMS").read_bytes() != expected.encode():
        raise ValueError("The cached packages do not match SHA256SUMS.")
    return result


def uploaded(release):
    return {
        a["name"]: a["digest"] for a in release["assets"] if a["state"] == "uploaded"
    }


def prepare(sha):
    manifest = tomllib.loads(output("git", "show", f"{sha}:Cargo.toml"))
    version = manifest["workspace"]["package"]["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Expected a numeric Quickmote version.")
    tag = f"v{version}"
    release = existing_release(tag, sha)
    if release and (not release["draft"] or set(FILES) <= uploaded(release).keys()):
        log(f"Preserving existing release {tag} at {sha}.")
        return True
    run = verified_run(sha)
    if not run:
        return False

    directory = Path("dist/local") / sha
    if not directory.exists():
        if release:
            raise ValueError(
                f"Review the incomplete draft for {tag} before continuing."
            )
        log(f"Building {tag} from {sha} with Linux run {run}.")
        with open("last-build.log", "w") as stream:
            subprocess.run(
                ["scripts/build-local-release.sh", sha, run],
                check=True,
                stdout=stream,
                stderr=subprocess.STDOUT,
                env=dict(os.environ, QUICKMOTE_RELEASE_AGENT="1"),
            )
    hashes = digests(directory)
    # The hosted workflow may have finished while this machine was building.
    release = existing_release(tag, sha)
    notes = NOTES.format(sha=sha)
    if release:
        if not release["draft"] or set(FILES) <= uploaded(release).keys():
            log(f"Preserving existing release {tag} at {sha}.")
            return True
        # Resume only our own interrupted upload. Never replace assets.
        if not (release["body"] or "").startswith(notes) or any(
            a["state"] != "uploaded"
            or a["name"] not in hashes
            or a["digest"] != "sha256:" + hashes[a["name"]]
            for a in release["assets"]
        ):
            raise ValueError(
                f"Review the incomplete draft for {tag} before continuing."
            )
        missing = [directory / name for name in FILES if name not in uploaded(release)]
        output("gh", "release", "upload", tag, "--repo", REPO, *missing)
    else:
        output(
            "gh",
            "release",
            "create",
            tag,
            "--repo",
            REPO,
            "--draft",
            "--target",
            sha,
            "--generate-notes",
            "--title",
            f"Quickmote {version}",
            "--notes",
            notes,
            *(directory / name for name in FILES),
        )
    release = existing_release(tag, sha)
    if (
        not release
        or not release["draft"]
        or any(
            uploaded(release).get(name) != "sha256:" + digest
            for name, digest in hashes.items()
        )
    ):
        raise ValueError(f"Could not verify all draft assets for {tag}.")
    log(f"Verified draft {tag} at {sha} with both packages and SHA256SUMS.")
    return True


def save(state):
    temporary = Path("state.tmp")
    temporary.write_text(json.dumps(state) + "\n")
    temporary.replace("state.json")


def tick():
    state_file = Path("state.json")
    state = (
        json.loads(state_file.read_text()) if state_file.exists() else {"pending": []}
    )
    head = api("git/ref/heads/main")["object"]["sha"]
    previous = state.get("head")
    if previous != head:
        output(
            "git",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            ORIGIN,
            f"refs/heads/main:{MAIN}",
        )
        if output("git", "rev-parse", MAIN) != head:
            raise ValueError("main changed while fetching. Retrying next time.")
        # Start with today's tip. Catch up on intervening merges after sleep.
        new = [head]
        if previous:
            output("git", "merge-base", "--is-ancestor", previous, head)
            new = output(
                "git", "rev-list", "--reverse", "--first-parent", f"{previous}..{head}"
            ).splitlines()
        state["pending"].extend(new)
        state["head"] = head
        save(state)
    for sha in state["pending"].copy():
        try:
            if prepare(sha):
                state["pending"].remove(sha)
                save(state)
        except (ValueError, OSError, subprocess.SubprocessError) as error:
            log(f"Pending {sha}: {error}")


if __name__ == "__main__":
    if Path(__file__).resolve().parent != HOME / "scripts" or sys.argv[1:] != ["--run"]:
        sys.exit("Run the installed Quickmote release agent through launchd.")
    os.umask(0o077)
    os.chdir(HOME)
    os.environ.update(
        GH_REPO=REPO,
        GH_HOST="github.com",
        GH_PROMPT_DISABLED="1",
        GIT_TERMINAL_PROMPT="0",
    )
    with open("agent.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        tick()
