#!/usr/bin/env bash
# Tag creation is restricted to maintainers. Leave the protected tag for publication.
set -euo pipefail
[[ "$GITHUB_EVENT_NAME" == push && "$GITHUB_REF" == refs/heads/main ]] || exit 1
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || exit 1
[[ "$(git rev-parse HEAD)" == "$GITHUB_SHA" ]] || exit 1
tag="v$VERSION"
cd packages
assets=(quickmote-amd64.deb)
for asset in "${assets[@]}"; do
    [[ -s "$asset" && -f "$asset" && ! -L "$asset" ]] || exit 1
done
sha256sum "${assets[@]}" > SHA256SUMS

# A previous draft can exist without a tag. Fail closed on API errors or a different SHA.
refs=$(gh api "repos/{owner}/{repo}/git/matching-refs/tags/$tag")
existing=$(jq -r --arg ref "refs/tags/$tag" '.[] | select(.ref == $ref) | .object.sha' <<< "$refs")
if [[ -n "$existing" && "$existing" != "$GITHUB_SHA" ]]; then
    echo "$tag already points to another object" >&2
    exit 1
fi

releases=$(gh api --paginate --slurp "repos/{owner}/{repo}/releases?per_page=100")
match=$(jq -c --arg tag "$tag" '[.[][] | select(.tag_name == $tag)]' <<< "$releases")
if [[ "$match" != "[]" ]]; then
    echo "Preserving the existing release. Review conflicting or incomplete uploads manually."
    jq -e --arg sha "$GITHUB_SHA" --arg existing "$existing" '
        length == 1 and (.[0] |
        (if .draft then .target_commitish == $sha else $existing == $sha end) and
        ([.assets[] | select(.state == "uploaded") | .name] |
          contains(["quickmote-amd64.deb", "SHA256SUMS"])))' <<< "$match"
    exit 0
fi

gh release create "$tag" --draft --generate-notes --target "$GITHUB_SHA" \
    --title "Quickmote $VERSION" \
    --notes "Test Linux build for $GITHUB_SHA. The Debian package is unsigned. Build, sign, and notarize Quickmote.dmg locally on macOS, review Linux signing, attach the signed installers, and regenerate SHA256SUMS before public distribution." \
    "${assets[@]}" SHA256SUMS
