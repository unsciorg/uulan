#!/usr/bin/env bash
# Release notes for a tag, from the commits since the previous tag of the same app (CI's release
# jobs):
#   tools/release-notes.sh v0.4.0 > notes.md          the desktop apps (Mac, Windows)
#   tools/release-notes.sh android-v0.1.0 > notes.md  the Android app
#   tools/release-notes.sh ios-v0.1.0 > notes.md      the iOS app
# Each app is released on its own and lists only the commits that touch it: the desktop apps
# leave out commits that only change the phone apps (mobile/ and their build files), a phone app
# takes the commits to its own folder and the shared Rust code (crates/core, crates/mobile-ffi;
# iOS also host/Sources/UulanAppleCore). A scope naming another app drops a commit as well:
# "fix(android): …" is left out of the desktop and iOS notes ("mobile" is both phones; "mac",
# "macos", "windows", "desktop" the desktop apps).
#
# Commit subjects read "type: 说明" or "type(scope): 说明" (Conventional Commits), written for
# users, and are sorted by type:
#   feat, perf    -> 功能
#   fix           -> 修复
#   anything else -> 其他 (docs, ci, build, refactor, test, chore, and subjects without a type)
# "chore(release): …" (the version bump) is left out. "type!: …" marks a change that doesn't
# work with older versions: listed with 「不兼容」 in front.
# Commits from before this convention take their entries from tools/release-notes-overrides.txt.
set -euo pipefail
tag=${1:?usage: tools/release-notes.sh TAG}
root=$(cd "$(dirname "$0")/.." && pwd)
overrides=$root/tools/release-notes-overrides.txt
phone_build=(tools/build-android.sh tools/build-android-ffi.sh tools/package-android.sh .github/workflows/android.yml
  tools/build-ios.sh tools/build-ios-ffi.sh tools/package-ios-ipa.sh .github/workflows/ios.yml)
case $tag in
  android-v[0-9]*)
    app=android prefix=android-v own=mobile/android
    paths=(mobile/android crates/core crates/mobile-ffi tools/build-android.sh tools/build-android-ffi.sh
      tools/package-android.sh .github/workflows/android.yml)
    other_scopes='ios|mac|macos|windows|desktop'
    ;;
  ios-v[0-9]*)
    app=ios prefix=ios-v own=mobile/ios
    paths=(mobile/ios crates/core crates/mobile-ffi host/Sources/UulanAppleCore host/Package.swift tools/build-ios.sh
      tools/build-ios-ffi.sh tools/package-ios-ipa.sh .github/workflows/ios.yml)
    other_scopes='android|mac|macos|windows|desktop'
    ;;
  v[0-9]*)
    app=desktop prefix=v own=
    paths=(. ':(exclude)mobile')
    for f in "${phone_build[@]}"; do paths+=(":(exclude)$f"); done
    other_scopes='android|ios|mobile'
    ;;
  *)
    echo "unknown tag $tag: v*, android-v* or ios-v*" >&2
    exit 1
    ;;
esac
version=${tag#"$prefix"}
prev=$(git describe --tags --abbrev=0 --match "$prefix[0-9]*" "$tag^" 2>/dev/null || true)
range=$tag
if [[ -n $prev ]]; then
  range=$prev..$tag
elif [[ -n $own ]]; then
  # A phone app's first release: from the commit that added it, not the whole history.
  first=$(git log --reverse --format=%H "$tag" -- "$own" | head -1)
  if [[ -n $first ]] && git rev-parse -q --verify "$first^" >/dev/null; then
    range=$first^..$tag
  fi
fi

feat=()
fix=()
other=()
add() {
  local s=$1 re='^([a-z]+)(\([^)]*\))?(!)?:[[:space:]]*(.+)$'
  if [[ $s =~ $re ]]; then
    local type=${BASH_REMATCH[1]} scope=${BASH_REMATCH[2]} bang=${BASH_REMATCH[3]} text=${BASH_REMATCH[4]}
    [[ $type == chore && $scope == "(release)" ]] && return 0
    [[ $scope =~ ^\(($other_scopes)\)$ ]] && return 0
    [[ -n $bang ]] && text="**不兼容**：$text"
    case $type in
      feat | perf) feat+=("$text") ;;
      fix) fix+=("$text") ;;
      *) other+=("$text") ;;
    esac
  else
    other+=("$s")
  fi
}

while IFS=$'\t' read -r sha subject; do
  mapped=
  if [[ -f $overrides ]]; then
    mapped=$(awk -v sha="$sha" '
      /^[[:space:]]*(#|$)/ { next }
      index(sha, $1) == 1 { $1 = ""; sub(/^[[:space:]]+/, ""); print }' "$overrides")
  fi
  if [[ -n $mapped ]]; then
    while IFS= read -r line; do add "$line"; done <<<"$mapped"
  else
    add "$subject"
  fi
done < <(git log --reverse --no-merges --format='%H%x09%s' "$range" -- "${paths[@]}")

section() {
  local title=$1
  shift
  [[ $# -gt 0 ]] || return 0
  printf '## %s\n\n' "$title"
  printf -- '- %s\n' "$@"
  printf '\n'
}
section 功能 ${feat[@]+"${feat[@]}"}
section 修复 ${fix[@]+"${fix[@]}"}
section 其他 ${other[@]+"${other[@]}"}

case $app in
android)
  cat <<EOF
## 下载

- \`uulan-android-$version.apk\`：Android 8.0 及以上的手机和平板。下载后打开安装，第一次要允许浏览器或文件管理器「安装未知应用」。
  以后的版本直接安装新的 APK 覆盖更新，设置和连接过的电脑都保留（每个版本都用同一个签名，所以能覆盖安装）。
EOF
  ;;
ios)
  cat <<EOF
## 下载

- \`uulan-ios-$version-unsigned.ipa\`：iPhone 和 iPad，iOS / iPadOS 16 及以上。没有签名，要自己签名安装：用 AltStore、SideStore
  或 Sideloadly 加上自己的 Apple ID 安装（免费 Apple ID 签的 7 天后过期，要续签，AltStore / SideStore 可以自动续签），
  或者在支持的系统版本上用 TrollStore 安装（不用续签）。第一次打开要允许「本地网络」，否则找不到也连不上局域网里的电脑。
EOF
  ;;
desktop)
  cat <<'EOF'
## 下载

- **Windows**：`uulan-windows-x64-setup.exe` 安装包。默认装上系统服务与虚拟显示器驱动，对方电脑锁屏、登录界面、UAC 弹窗、无显示器或熄屏都能正常使用；已经装过的，运行新版安装包（或在应用内点「立即更新」）即可覆盖更新，设置和上次选项都会保留。
- **Mac**（macOS 14 及以上）：Apple 芯片用 `uulan-macos-arm64.pkg`，Intel 芯片用 `uulan-macos-x64.pkg`，安装和更新都用它：会先退出正在运行的 uulan，装到「应用程序」，再自动打开。
  安装包没有 Apple 开发者签名：第一次打开会被拦下，到「系统设置 › 隐私与安全性」点「仍要打开」。第一次使用要允许「屏幕录制」和「辅助功能」，在「本机」页打开「允许被控」后 uulan 会提示；以后更新会保留这两项权限，不用重新允许（从签名还不固定的旧版本更新过来时，安装包会自动清理旧授权让你重新允许一次）。
EOF
  ;;
esac

repo=${GITHUB_REPOSITORY:-}
if [[ -z $repo ]]; then
  repo=$(git remote get-url origin 2>/dev/null | sed -E 's#^(git@github\.com:|https://github\.com/)##; s#\.git$##')
fi
if [[ -n $prev && -n $repo ]]; then
  printf '\n**完整变更**：https://github.com/%s/compare/%s...%s\n' "$repo" "$prev" "$tag"
fi
