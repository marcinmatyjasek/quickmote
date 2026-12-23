#!/usr/bin/env bash
# Install an opt-in, per-user agent. Never execute scripts from a working branch on a timer.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
if [[ "$(uname -s)-$(uname -m)" != Darwin-arm64 || "$EUID" == 0 ]]; then
    echo "Install from an Apple silicon macOS user session without sudo." >&2
    exit 1
fi
label=io.quickmote.local-release
domain="gui/$UID"
agent="$HOME/Library/LaunchAgents/$label.plist"
root="$HOME/Library/Application Support/QuickmoteRelease"
if [[ -e "$agent" ]] || launchctl print "$domain/$label" >/dev/null 2>&1; then
    echo "The release agent is already installed. Unload it before reinstalling." >&2
    exit 1
fi

export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
for tool in gh jq ffmpeg cargo swift python3; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
python3 -I -c 'import tomllib'
if [[ "$(gh api repos/marcinmatyjasek/quickmote --jq '.permissions.push')" != true ]]; then
    echo "The GitHub CLI account needs write access to the Quickmote repository." >&2
    exit 1
fi
mkdir -p "$HOME/Library/LaunchAgents" "$root/scripts"
if [[ ! -d "$root/.git" ]]; then
    git init --quiet "$root"
    git -C "$root" remote add origin https://github.com/marcinmatyjasek/quickmote.git
fi
install -m 700 scripts/release_agent.py scripts/build-local-release.sh "$root/scripts/"
python3 -I - "$agent" "$label" "$root" <<'PY'
import os
import plistlib
import shutil
import sys
from pathlib import Path

agent, label, root = sys.argv[1:]
log = str(Path(root) / "agent.log")
with open(agent, "xb") as stream:
    plistlib.dump({
        "Label": label,
        "ProgramArguments": [shutil.which("python3"), "-I", "-B", root + "/scripts/release_agent.py", "--run"],
        "EnvironmentVariables": {"PATH": os.environ["PATH"]},
        "WorkingDirectory": root,
        "RunAtLoad": True,
        "StartInterval": 300,
        "ProcessType": "Background",
        "StandardOutPath": log,
        "StandardErrorPath": log,
    }, stream)
PY
plutil -lint "$agent"
launchctl bootstrap "$domain" "$agent"
echo "Installed $label. Checks main every five minutes and creates drafts only."
