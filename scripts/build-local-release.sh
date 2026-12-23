#!/usr/bin/env bash
# Build the test installer from a trusted release commit without a macOS runner.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $# -lt 1 || $# -gt 2 || ( $# -eq 2 && ! $2 =~ ^[1-9][0-9]*$ ) ]]; then
    echo "Usage: scripts/build-local-release.sh <git-ref> [release-run-id]" >&2
    exit 2
fi

commit=$(git rev-parse --verify --end-of-options "$1^{commit}")
git_dir=$(git rev-parse --absolute-git-dir)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/source" "$work/packages"
echo "==> Preparing Quickmote from $commit"
git archive "$commit" | tar -xf - -C "$work/source"
version=$(cd "$work/source" && GIT_DIR="$git_dir" python3 -I scripts/version.py release --base "$commit^1")

# A queued Mac job does not prevent downloading the already tested Linux package.
assets=(Quickmote.dmg)
export QUICKMOTE_BUILD_NUMBER=1
if [[ $# -eq 2 ]]; then
    run="repos/{owner}/{repo}/actions/runs/$2"
    info=$(gh api "$run")
    if ! jq -e --arg sha "$commit" '
        .path == ".github/workflows/release.yml" and .event == "push" and
        .head_branch == "main" and .head_sha == $sha and
        .head_repository.id == .repository.id' <<< "$info" >/dev/null; then
        echo "Expected a Release run for a push to main at $commit." >&2
        exit 1
    fi
    QUICKMOTE_BUILD_NUMBER=$(jq -er '.run_number' <<< "$info")
    if ! gh api "$run/jobs" | jq -e '
        any(.jobs[]; .name == "verify / ci-check" and .conclusion == "success")' >/dev/null; then
        echo "Ubuntu verification has not passed for this run." >&2
        exit 1
    fi
    artifact=$(gh api "$run/artifacts" | jq -er '
        [.artifacts[] | select(.name == "linux-amd64" and .expired == false)] |
        if length == 1 then .[0] else error("Expected one available linux-amd64 artifact") end')
    id=$(jq -er '.id' <<< "$artifact")
    digest=$(jq -er '.digest' <<< "$artifact")
    gh api "repos/{owner}/{repo}/actions/artifacts/$id/zip" > "$work/linux.zip"
    if [[ "$digest" != "sha256:$(shasum -a 256 < "$work/linux.zip" | awk '{print $1}')" ]]; then
        echo "The Linux download does not match the artifact digest." >&2
        exit 1
    fi
    deb="$work/packages/quickmote-amd64.deb"
    unzip -p "$work/linux.zip" quickmote-amd64.deb > "$deb"
    # macOS bsdtar reads both the Debian ar container and its control archive.
    control=$(tar -xOf "$deb" 'control.tar.*' | tar -xOf - ./control)
    if ! grep -Fxq 'Package: quickmote' <<< "$control" ||
       ! grep -Fxq 'Architecture: amd64' <<< "$control" ||
       ! grep -Fxq "Version: $version" <<< "$control"; then
        echo "Expected the Quickmote $version amd64 Debian package." >&2
        exit 1
    fi
    assets+=(quickmote-amd64.deb)
fi

(
    cd "$work/source"
    unset QUICKMOTE_BIN QUICKMOTE_PREVIOUS_BIN QUICKMOTE_NOTARY_PROFILE CARGO_TARGET_DIR
    export QUICKMOTE_CODESIGN_IDENTITY=- QUICKMOTE_DIST_DIR="$work/packages"
    export QUICKMOTE_EXPECTED_VERSION="$version"
    cargo metadata --format-version 1 --no-deps --locked |
        jq -e --arg v "$version" 'all(.packages[]; .version == $v)' >/dev/null
    scripts/verify-macos.sh
    scripts/build-dmg.sh
    scripts/test-package.sh "$work/packages/Quickmote.dmg"
)

# Only expose complete, tested sets. Never replace the running app or a previous build.
(cd "$work/packages" && shasum -a 256 "${assets[@]}" > SHA256SUMS)
mkdir -p dist/local
if [[ "${QUICKMOTE_RELEASE_AGENT:-}" == 1 && $# -eq 2 ]]; then
    # The agent has its own checkout and reuses a verified set after an upload error.
    dest="dist/local/$commit"
    [[ ! -e "$dest" && ! -L "$dest" ]] || exit 1
    mv "$work/packages" "$dest"
else
    dest=$(mktemp -d "dist/local/v$version-${commit:0:12}.XXXXXXXX")
    mv "$work/packages/"* "$dest/"
fi
echo "Verified test packages for $commit in $dest/"
