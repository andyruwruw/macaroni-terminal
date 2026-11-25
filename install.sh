#!/bin/sh
# Installs or updates macaroni from its GitHub releases, for macOS on Apple silicon:
#
#   curl -fsSL https://raw.githubusercontent.com/andyruwruw/macaroni-terminal/main/install.sh | sh
#
# Downloads the newest release (pre-releases included; set MACARONI_VERSION to pick one, such
# as 0.1.0-alpha.4), checks it against the release's SHA256SUMS, and installs macaroni.app to
# /Applications (~/Applications if that isn't writable), the same place `./rebuild` builds to.
# Downloaded with curl, it isn't quarantined, so Gatekeeper doesn't stop the first launch. A
# running macaroni is quit (it saves its session) and opened again. Settings and data are
# never touched. MACARONI_UNINSTALL=1 removes it instead.
set -eu

repo=andyruwruw/macaroni-terminal

fail() {
    echo "macaroni install: $*" >&2
    exit 1
}

[ "$(uname -s)" = Darwin ] || fail "this script is for macOS; on Windows, use install.ps1"
[ "$(uname -m)" = arm64 ] || fail "macaroni's macOS release is for Apple silicon only"

dest=/Applications/macaroni.app
[ -w /Applications ] || dest="$HOME/Applications/macaroni.app"

# Whether the installed app is running.
running() {
    pgrep -f "^$dest/" >/dev/null 2>&1
}

# Quits the installed app as Cmd+Q would and waits for it, killing it after 10 seconds.
quit_app() {
    running || return 1
    echo "Quitting macaroni..."
    osascript -e 'tell application id "dev.macaroni.terminal" to quit' >/dev/null 2>&1 || pkill -TERM -f "^$dest/" || true
    i=0
    while running && [ $i -lt 40 ]; do sleep 0.25; i=$((i + 1)); done
    pkill -KILL -f "^$dest/" 2>/dev/null || true
    return 0
}

if [ "${MACARONI_UNINSTALL:-}" = 1 ]; then
    quit_app || true
    rm -rf "$dest"
    echo "Removed $dest. Settings and data are kept."
    exit 0
fi

api="https://api.github.com/repos/$repo/releases"
if [ -n "${MACARONI_VERSION:-}" ]; then
    release=$(curl -fsSL "$api/tags/v$MACARONI_VERSION") || fail "no release v$MACARONI_VERSION"
else
    # /releases/latest skips pre-releases; the list is newest first and includes them.
    release=$(curl -fsSL "$api?per_page=1") || fail "couldn't reach GitHub"
fi
# The download URLs, without needing jq.
urls=$(printf '%s' "$release" | grep -o '"browser_download_url": *"[^"]*"' | sed 's/.*"\(https[^"]*\)"$/\1/')
zip_url=$(printf '%s\n' "$urls" | grep -- '-macos-arm64\.zip$' | head -n 1) || true
sums_url=$(printf '%s\n' "$urls" | grep '/SHA256SUMS$' | head -n 1) || true
[ -n "$zip_url" ] || fail "the release has no macOS download"
[ -n "$sums_url" ] || fail "the release has no SHA256SUMS to check the download against"
name=${zip_url##*/}

temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT

echo "Downloading $name..."
curl -fsSL -o "$temp/$name" "$zip_url"
curl -fsSL -o "$temp/SHA256SUMS" "$sums_url"
expected=$(awk -v n="$name" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1; exit }' "$temp/SHA256SUMS")
actual=$(shasum -a 256 "$temp/$name" | awk '{ print $1 }')
[ -n "$expected" ] && [ "$actual" = "$expected" ] || fail "$name didn't match its SHA-256; nothing was installed"

ditto -x -k "$temp/$name" "$temp/unpacked"
[ -d "$temp/unpacked/macaroni.app" ] || fail "$name doesn't hold macaroni.app"

if [ -n "${MACARONI_SOCKET:-}" ]; then
    # Quitting from a macaroni terminal would end this script with it. A running app keeps
    # its files after they're replaced, so install now and leave the restart to the user.
    was_running=inside
else
    was_running=no
    quit_app && was_running=yes
fi

mkdir -p "$(dirname "$dest")"
rm -rf "$dest"
# ditto keeps the bundle's symlinks, permissions and signature intact.
ditto "$temp/unpacked/macaroni.app" "$dest"
xattr -dr com.apple.quarantine "$dest" 2>/dev/null || true

echo "Installed macaroni to $dest."
echo "macaroni-cli is at $dest/Contents/MacOS/macaroni-cli."
if [ "$was_running" = inside ]; then
    echo "Quit and reopen macaroni to use the new version."
else
    open "$dest"
fi
