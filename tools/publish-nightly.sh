#!/usr/bin/env bash
# Publishes or updates the rolling `nightly` GitHub pre-release for one build channel
# (`desktop`, `android`, or `ios`), leaving the other channels' assets and table rows intact.
# Assets of the channel that are not among the given ones are removed.
#
# Usage:
#   tools/publish-nightly.sh <desktop|android|ios> <asset1> [asset2 ...]
#   tools/publish-nightly.sh --render-body <channel> <repo> <sha> <timestamp> <file_list>
#     (reads existing body on stdin, writes updated body to stdout; used internally & by tests)
#
# Environment (when publishing):
#   GH_TOKEN            GitHub token with contents:write
#   GITHUB_REPOSITORY   owner/repo
#   GITHUB_SHA          full commit SHA being published
set -euo pipefail

render_body() {
  local channel=$1 repo=$2 sha=$3 ts=$4 files_desc=$5
  local py_script
  py_script=$(cat <<'PY'
import sys

channel, repo, sha, ts, files_desc = sys.argv[1:6]
short = sha[:7]
commit_md = f"[`{short}`](https://github.com/{repo}/commit/{sha})"

labels = {
    "desktop": ("桌面端 (macOS / Windows)", "`uulan-macos-arm64-nightly.pkg`、`uulan-macos-x64-nightly.pkg`、`uulan-windows-x64-nightly-setup.exe`"),
    "android": ("Android", "`uulan-android-nightly.apk`"),
    "ios": ("iOS (未签名 IPA)", "`uulan-ios-nightly-unsigned.ipa`"),
}
if channel not in labels:
    sys.exit(f"unknown channel: {channel}")

def make_row(ch, commit_cell, ts_cell, files_cell):
    name, default_files = labels[ch]
    files = files_cell or default_files
    return f"| {name} | {commit_cell} | {ts_cell} | {files} <!-- nightly:{ch} --> |"

existing = sys.stdin.read()
marker = f"<!-- nightly:{channel} -->"
new_row = make_row(channel, commit_md, ts, files_desc)

if marker in existing:
    out_lines = [new_row if marker in line else line for line in existing.splitlines()]
    sys.stdout.write("\n".join(out_lines) + "\n")
else:
    rows = []
    for ch in ("desktop", "android", "ios"):
        if ch == channel:
            rows.append(new_row)
        else:
            rows.append(make_row(ch, "尚未构建", "—", ""))
    body = (
        "自动从 `main` 分支最新提交构建的滚动测试版（Pre-release），用于提前体验新功能或验证问题修复。\n"
        f"稳定正式版请前往 [Latest Release](https://github.com/{repo}/releases/latest)。\n\n"
        "各端按最近一次对应代码改动独立更新（未改动的平台保留上一次构建产物）：\n\n"
        "| 平台 | 最新构建提交 | 更新时间 (UTC) | 文件 |\n"
        "|---|---|---|---|\n"
        + "\n".join(rows)
        + "\n\n"
        "> 校验文件：`SHA256SUMS-desktop`、`SHA256SUMS-android`、`SHA256SUMS-ios`。\n"
    )
    sys.stdout.write(body)
PY
)
  python3 -c "$py_script" "$channel" "$repo" "$sha" "$ts" "$files_desc"
}

if [[ ${1:-} == --render-body ]]; then
  shift
  render_body "$@"
  exit 0
fi

channel=${1:?usage: publish-nightly.sh <desktop|android|ios> <asset1> [asset2 ...]}
shift
if [[ $# -eq 0 ]]; then
  echo "error: at least one asset file is required" >&2
  exit 1
fi

case $channel in
  desktop) own='uulan-(macos|windows)-' ;;
  android|ios) own="uulan-$channel-" ;;
  *) echo "error: unknown channel '$channel' (expected desktop, android, or ios)" >&2; exit 1 ;;
esac

repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}
sha=${GITHUB_SHA:?GITHUB_SHA is required}
: "${GH_TOKEN:?GH_TOKEN is required}"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Stage assets with their basenames and compute a per-channel SHA256SUMS file.
upload_files=()
staged_names=()
files_desc=""
for src in "$@"; do
  [[ -f $src ]] || { echo "error: asset not found: $src" >&2; exit 1; }
  base=$(basename "$src")
  cp "$src" "$work/$base"
  upload_files+=("$work/$base")
  staged_names+=("$base")
  if [[ -n $files_desc ]]; then
    files_desc+="、\`$base\`"
  else
    files_desc="\`$base\`"
  fi
done

sum_file="$work/SHA256SUMS-$channel"
(
  cd "$work"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "${staged_names[@]}" > "$sum_file"
  else
    shasum -a 256 -- "${staged_names[@]}" > "$sum_file"
  fi
)
upload_files+=("$sum_file")

ts=$(date -u '+%Y-%m-%d %H:%M')
init_body="$work/init-body.md"
printf '' | render_body "$channel" "$repo" "$sha" "$ts" "$files_desc" > "$init_body"

# Ensure the `nightly` pre-release exists (tolerate a concurrent workflow creating it first).
if ! gh release view nightly --repo "$repo" >/dev/null 2>&1; then
  gh release create nightly \
    --repo "$repo" \
    --title "Nightly (main)" \
    --prerelease \
    --latest=false \
    --target main \
    --notes-file "$init_body" \
    || gh release view nightly --repo "$repo" >/dev/null 2>&1
fi

# Point the `nightly` tag to the current tip of `main` so it never moves backwards when an
# earlier workflow run finishes after a newer one.
main_sha=$(gh api "repos/$repo/git/ref/heads/main" --jq .object.sha 2>/dev/null || echo "$sha")
gh api -X PATCH "repos/$repo/git/refs/tags/nightly" -f sha="$main_sha" -F force=true >/dev/null 2>&1 || true

# Upload this channel's assets (only clobbering files with the exact same names).
uploaded=0
for attempt in 1 2 3; do
  if gh release upload nightly --repo "$repo" --clobber "${upload_files[@]}"; then
    uploaded=1
    break
  fi
  echo "warning: upload attempt $attempt failed, retrying..." >&2
  sleep $((attempt * 2))
done
if [[ $uploaded -ne 1 ]]; then
  echo "error: failed to upload nightly assets for $channel" >&2
  exit 1
fi

# What this channel published before and no longer does (the desktop's portable exe and Mac zip):
# an upload alone would leave it there for good, at its old build.
if names=$(gh release view nightly --repo "$repo" --json assets --jq '.assets[].name'); then
  while IFS= read -r name; do
    [[ $name =~ ^$own ]] || continue
    printf '%s\n' "${staged_names[@]}" | grep -Fxq -- "$name" && continue
    echo "removing $name: no longer published"
    gh release delete-asset nightly "$name" --repo "$repo" --yes || echo "warning: can't remove $name" >&2
  done <<<"$names"
else
  echo "warning: can't list the nightly assets, old ones stay" >&2
fi

# Update only this channel's row in the release body, retrying if another workflow updated
# the body concurrently.
short=${sha:0:7}
body_file="$work/body.md"
for attempt in 1 2 3; do
  # Unreadable notes are not empty ones: rewriting them would drop the other channels' rows.
  if ! cur=$(gh release view nightly --repo "$repo" --json body --jq .body); then
    echo "warning: can't read the nightly release notes (attempt $attempt)" >&2
    sleep $((attempt * 2))
    continue
  fi
  printf '%s' "$cur" | render_body "$channel" "$repo" "$sha" "$ts" "$files_desc" > "$body_file"
  gh release edit nightly \
    --repo "$repo" \
    --title "Nightly (main)" \
    --prerelease \
    --latest=false \
    --notes-file "$body_file"
  sleep 2
  verify=$(gh release view nightly --repo "$repo" --json body --jq .body 2>/dev/null || true)
  if grep -F "<!-- nightly:$channel -->" <<<"$verify" | grep -Fq "\`$short\`"; then
    break
  fi
  echo "info: nightly release body changed concurrently, re-applying $channel row (attempt $attempt)" >&2
done

echo "published nightly ($channel) @ $short: ${upload_files[*]##*/}"
