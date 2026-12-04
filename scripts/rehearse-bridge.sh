#!/usr/bin/env bash
# Rehearse the BRIDGE release on this Mac: an installed Tauri Civet.app
# updating itself to the GPUI app through the Tauri app's own updater
# (tauri-plugin-updater 2.14.0, run by scripts/bridge-rehearsal on Tauri's
# mock runtime). Throwaway key, local feed, copies in a work folder only;
# nothing is shown on screen and nothing outside the work folder changes.
#
#   scripts/rehearse-bridge.sh /path/to/Tauri/Civet.app [WORKDIR]
#
# The Tauri app is only read (copied with ditto): use one unpacked in a
# scratch folder, e.g. Civet_0.8.2_macos-aarch64.app.tar.gz from the v0.8.2
# release, rather than an installed copy.
# 1. builds the GPUI bundle at the workspace version, or the Tauri app's next
#    patch if that is not newer (dev-hooks, so its first run below can be
#    checked hidden) with scripts/bundle.sh, trusting the throwaway key, its
#    update tarball signed with it;
# 2. serves it + latest.json on 127.0.0.1;
# 3. the Tauri updater (configured with the throwaway public key, as the real
#    app is with the real one) checks, downloads, verifies and installs it
#    over a copy of the Tauri Civet.app;
# 4. checks the swapped bundle (version, identity, executable, signature,
#    no leftovers) and starts it hidden (CIVET_DEV_BACKGROUND, scratch
#    CIVET_STATE_DIR, CIVET_DEV_UPDATE=1) against the same feed: it must run
#    from the swapped bundle, find itself up to date and quit.
#
# What it does not cover: the Tauri app's UI ("Restart to update") and its
# relaunch (`open -n` on the bundle; tauri 2.12 process::restart), nor the
# production key (rehearsals never use it).
# Needs: the Tauri CLI (TAURI_CLI), python3, rsync. SKIP_BUILD=1 reuses WORKDIR/gpui.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
root=$PWD
tauri_app=${1:?usage: scripts/rehearse-bridge.sh /path/to/Tauri/Civet.app [WORKDIR]}
[ -d "$tauri_app/Contents" ] || { echo "error: $tauri_app is not an app bundle" >&2; exit 1; }
work=${2:-$(mktemp -d -t civet-bridge)}
mkdir -p "$work"
work=$(cd "$work" && pwd)
case "$work" in /Applications*) echo "error: the work folder must be a scratch folder" >&2; exit 1 ;; esac
port=${REHEARSAL_PORT:-18766}
base="http://127.0.0.1:$port"
arch=$(uname -m); [ "$arch" = arm64 ] && arch=aarch64
read -r -a tauri_cli <<<"${TAURI_CLI:-npx --yes @tauri-apps/cli@2.12.3}"
step() { echo; echo "==> $*"; }
fail() { echo "BRIDGE REHEARSAL FAILED: $*" >&2; exit 1; }

install="$work/install"
app="$install/Civet.app"
exe="$app/Contents/MacOS/civet-desktop"
pids=()
cleanup() {
    for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null || true; done
    for p in $(pgrep -f "^$exe" 2>/dev/null) $(pgrep -f "$work/state" 2>/dev/null); do
        kill "$p" 2>/dev/null || true
    done
}
trap cleanup EXIT

workspace_version=$(scripts/check-version.sh)
plist() { /usr/libexec/PlistBuddy -c "Print :$2" "$1/Contents/Info.plist"; }
from=$(plist "$tauri_app" CFBundleShortVersionString)
[ "$(plist "$tauri_app" CFBundleIdentifier)" = dev.civet.desktop ] || fail "$tauri_app is not Civet"
# The GPUI build must be newer than the Tauri app (the bridge release is): the
# workspace version if it is, else the Tauri app's next patch.
core() { local c=${1%%-*}; IFS=. read -r a b d <<<"$c"; printf '%05d%05d%05d' "$a" "$b" "$d"; }
if [[ "$(core "$workspace_version")" > "$(core "$from")" ]]; then
    version=$workspace_version
else
    IFS=. read -r major minor patch <<<"${from%%-*}"
    version="$major.$minor.$((patch + 1))"
fi

step "throwaway key in $work/key"
mkdir -p "$work/key"
if [ ! -f "$work/key/bridge.key" ]; then
    "${tauri_cli[@]}" signer generate --ci -f -p throwaway -w "$work/key/bridge.key" >/dev/null
fi
pubkey=$(cat "$work/key/bridge.key.pub")

if [ "${SKIP_BUILD:-0}" != 1 ]; then
    step "GPUI bundle $version"
    # A copy of the tree; until app.rs calls updater::init at launch, the
    # copy gets that one line (see scripts/rehearse-update.sh).
    src="$work/src"
    rm -rf "$src"; mkdir -p "$src"
    rsync -a --exclude /target --exclude .git --exclude node_modules --exclude .claude ./ "$src/"
    if [ "$version" != "$workspace_version" ]; then
        echo "(building it as $version, newer than the Tauri app's $from)"
        sed -i '' "s/^version = \"$workspace_version\"$/version = \"$version\"/" "$src/Cargo.toml"
        conf="$src/crates/civet-desktop/tauri.conf.json"
        if [ -f "$conf" ]; then
            sed -i '' "s/^  \"version\": \"$workspace_version\"/  \"version\": \"$version\"/" "$conf"
        fi
        (cd "$src" && cargo update --workspace --offline -q)
    fi
    if ! grep -q 'updater::init(cx)' "$src/crates/civet-app/src/app.rs"; then
        echo "(app.rs does not call updater::init yet: wiring it in the copy)"
        perl -0pi -e 's/^(\s+)init\(cx\);\n/$1init(cx);\n$1crate::updater::init(cx);\n/m' \
            "$src/crates/civet-app/src/app.rs"
    fi
    target_dir=${CARGO_TARGET_DIR:-$root/target}
    case "$target_dir" in /*) ;; *) target_dir="$root/$target_dir" ;; esac
    (cd "$src" && CIVET_COMMIT=rehearsal CARGO_TARGET_DIR="$target_dir" \
        CIVET_UPDATER_PUBKEY="$pubkey" \
        TAURI_SIGNING_PRIVATE_KEY_PATH="$work/key/bridge.key" TAURI_SIGNING_PRIVATE_KEY_PASSWORD=throwaway \
        scripts/bundle.sh --arch "$arch" --features dev-hooks --no-daemons --out "$work/gpui" --base-url "$base")
fi
[ -f "$work/gpui/latest.json" ] || fail "no $work/gpui/latest.json"

step "Tauri updater harness"
(cd scripts/bridge-rehearsal && cargo build --release --locked -q)
harness=$root/scripts/bridge-rehearsal/target/release/bridge-rehearsal

step "feed on $base"
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$work/gpui" >"$work/http.log" 2>&1 &
pids+=($!)
for _ in $(seq 50); do curl -fsS "$base/latest.json" >/dev/null 2>&1 && break; sleep 0.1; done
curl -fsS "$base/latest.json" >/dev/null || fail "the feed server did not start"

step "Tauri $from -> GPUI $version through tauri-plugin-updater"
rm -rf "$install"; mkdir -p "$install"
ditto "$tauri_app" "$app"
"$harness" "$base/latest.json" "$pubkey" "$app" "$from"

step "the swapped bundle"
[ "$(plist "$app" CFBundleShortVersionString)" = "$version" ] || fail "Info.plist says $(plist "$app" CFBundleShortVersionString)"
[ "$(plist "$app" CFBundleIdentifier)" = dev.civet.desktop ] || fail "bundle id changed"
[ "$(plist "$app" CFBundleExecutable)" = civet-desktop ] || fail "executable name changed"
[ -x "$exe" ] || fail "no executable"
codesign --verify --strict --verbose=1 "$app" || fail "the installed bundle's signature is broken"
lipo -info "$exe"
leftovers=$(find "$install" -mindepth 1 -maxdepth 1 ! -name Civet.app)
[ -z "$leftovers" ] || fail "left next to the bundle: $leftovers"
find "$app" -name '._*' | grep -q . && fail "AppleDouble files in the bundle"

step "the GPUI app's first run (hidden)"
log="$work/update.log"
: > "$log"
mkdir -p "$work/state"
CIVET_DEV_BACKGROUND=1 CIVET_STATE_DIR="$work/state" CIVET_NO_UPDATE_CHECK=1 \
    CIVET_DEV_UPDATE=1 CIVET_DEV_UPDATE_LOG="$log" CIVET_UPDATE_ENDPOINT="$base/latest.json" \
    CIVET_CIVETD="$work/no-civetd" \
    "$exe" >"$work/app.log" 2>&1 &
pid=$!
pids+=("$pid")
for _ in $(seq 600); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
kill -0 "$pid" 2>/dev/null && fail "the GPUI app did not quit (see $log)"
cat "$log"
grep -q "v$version\] running $version from $exe; state dir $work/state;" "$log" \
    || fail "the GPUI app did not run from the swapped bundle"
grep -q "v$version\] up to date" "$log" || fail "the GPUI app did not find itself up to date"
echo
echo "BRIDGE REHEARSAL PASSED: Tauri $from installed GPUI $version with its own updater; the result runs."
echo "Work folder: $work"
