#!/usr/bin/env bash
# Rehearse an in-app update of the GPUI app end to end on this Mac, with a
# THROWAWAY key and a local feed, entirely off the screen. Nothing is signed
# with the real key, uploaded or installed outside the work folder; the app
# runs hidden (CIVET_DEV_BACKGROUND) on a scratch CIVET_STATE_DIR.
#
#   scripts/rehearse-update.sh [WORKDIR]     # default: a new mktemp -d folder
#
# 1. generates a throwaway updater key (tauri signer generate);
# 2. builds version N and N+1 (copies of this tree, the second with the patch
#    version bumped) with scripts/bundle.sh --features dev-hooks --no-daemons,
#    trusting the throwaway key (CIVET_UPDATER_PUBKEY), sharing target/;
# 3. serves N+1's tarball + latest.json with python3 -m http.server on 127.0.0.1;
# 4. tampered feed: runs N (CIVET_DEV_UPDATE=1) against a feed whose tarball
#    was altered after signing; N must reject it and stay N;
# 5. good feed: runs N again; it must download, verify, swap itself for N+1
#    and relaunch, and the relaunched N+1 must find nothing newer.
#
# The relaunch is the dev driver's (the swapped bundle's executable, started
# directly and hidden), not a release build's `open -n`, so nothing goes
# through LaunchServices. Never touches /Applications or ~/.civet.
# Needs: the Tauri CLI (TAURI_CLI, default npx --yes @tauri-apps/cli@2.12.3),
# python3, rsync. SKIP_BUILD=1 reuses WORKDIR/n and WORKDIR/next.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
root=$PWD
work=${1:-$(mktemp -d -t civet-rehearsal)}
mkdir -p "$work"
work=$(cd "$work" && pwd)
port=${REHEARSAL_PORT:-18765}
arch=$(uname -m); [ "$arch" = arm64 ] && arch=aarch64
read -r -a tauri_cli <<<"${TAURI_CLI:-npx --yes @tauri-apps/cli@2.12.3}"
step() { echo; echo "==> $*"; }
fail() { echo "REHEARSAL FAILED: $*" >&2; exit 1; }

install="$work/install"
app="$install/Civet.app"
exe="$app/Contents/MacOS/civet-desktop"
pids=()
cleanup() {
    for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null || true; done
    # Only this work folder's processes: copies of the rehearsal app, and any
    # daemon started on its state dir.
    for p in $(pgrep -f "^$exe" 2>/dev/null) $(pgrep -f "$work/state" 2>/dev/null); do
        kill "$p" 2>/dev/null || true
    done
}
trap cleanup EXIT

step "throwaway key in $work/key"
mkdir -p "$work/key"
if [ ! -f "$work/key/rehearsal.key" ]; then
    "${tauri_cli[@]}" signer generate --ci -f -p throwaway -w "$work/key/rehearsal.key" >/dev/null
fi
export CIVET_UPDATER_PUBKEY
CIVET_UPDATER_PUBKEY=$(cat "$work/key/rehearsal.key.pub")
export TAURI_SIGNING_PRIVATE_KEY_PATH="$work/key/rehearsal.key"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=throwaway

v_n=$(scripts/check-version.sh)
IFS=. read -r major minor patch <<<"${v_n%%-*}"
v_next="$major.$minor.$((patch + 1))"
base="http://127.0.0.1:$port"

# A copy of this tree at <version>, in <dir>. Until app.rs calls
# updater::init at launch, the copy gets that one line (the rehearsal tests
# the updater, not the wiring).
prepare_tree() { # <dir> <version>
    local dir=$1 v=$2
    rm -rf "$dir"; mkdir -p "$dir"
    rsync -a --exclude /target --exclude .git --exclude node_modules --exclude .claude ./ "$dir/"
    if [ "$v" != "$v_n" ]; then
        sed -i '' "s/^version = \"$v_n\"$/version = \"$v\"/" "$dir/Cargo.toml"
        local conf="$dir/crates/civet-desktop/tauri.conf.json"
        if [ -f "$conf" ]; then sed -i '' "s/^  \"version\": \"$v_n\"/  \"version\": \"$v\"/" "$conf"; fi
        (cd "$dir" && cargo update --workspace --offline -q)
    fi
    local app_rs="$dir/crates/civet-app/src/app.rs"
    if ! grep -q 'updater::init(cx)' "$app_rs"; then
        echo "(app.rs does not call updater::init yet: wiring it in the copy)"
        perl -0pi -e 's/^(\s+)init\(cx\);\n/$1init(cx);\n$1crate::updater::init(cx);\n/m' "$app_rs"
        grep -q 'crate::updater::init(cx)' "$app_rs" || fail "could not wire updater::init in $app_rs"
    fi
}
build() { # <dir> <out> [bundle.sh args]
    local dir=$1 out=$2; shift 2
    (cd "$dir" && CIVET_COMMIT=rehearsal CARGO_TARGET_DIR="$target_dir" \
        scripts/bundle.sh --arch "$arch" --features dev-hooks --no-daemons --out "$out" "$@")
}
target_dir=${CARGO_TARGET_DIR:-$root/target}
case "$target_dir" in /*) ;; *) target_dir="$root/$target_dir" ;; esac

if [ "${SKIP_BUILD:-0}" != 1 ]; then
    step "build N = $v_n"
    prepare_tree "$work/src-n" "$v_n"
    build "$work/src-n" "$work/n"
    step "build N+1 = $v_next"
    prepare_tree "$work/src-next" "$v_next"
    build "$work/src-next" "$work/next" --base-url "$base"
fi
tgz="Civet_${v_next}_macos-$arch.app.tar.gz"
[ -f "$work/next/latest.json" ] && [ -f "$work/next/$tgz" ] || fail "no N+1 build in $work/next"

step "feeds on $base"
feed="$work/feed"
rm -rf "$feed"; mkdir -p "$feed/tampered"
cp "$work/next/$tgz" "$work/next/latest.json" "$feed/"
# Same signature, one byte of the tarball changed.
cp "$work/next/$tgz" "$feed/tampered/$tgz"
printf '\x00' | dd of="$feed/tampered/$tgz" bs=1 seek=4096 conv=notrunc 2>/dev/null
cmp -s "$feed/$tgz" "$feed/tampered/$tgz" && fail "tampering did not change the tarball"
sed "s#$base/$tgz#$base/tampered/$tgz#" "$work/next/latest.json" > "$feed/tampered/latest.json"
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$feed" >"$work/http.log" 2>&1 &
pids+=($!)
for _ in $(seq 50); do curl -fsS "$base/latest.json" >/dev/null 2>&1 && break; sleep 0.1; done
curl -fsS "$base/latest.json" >/dev/null || fail "the feed server did not start"

rm -rf "$install"; mkdir -p "$install" "$work/state"
ditto "$work/n/Civet.app" "$app"
log="$work/update.log"
: > "$log"
plist_version() { /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist"; }

run_n() { # <endpoint>: run the installed app, hidden, until it quits (60 s at most)
    CIVET_DEV_BACKGROUND=1 CIVET_STATE_DIR="$work/state" CIVET_NO_UPDATE_CHECK=1 \
        CIVET_DEV_UPDATE=1 CIVET_DEV_UPDATE_LOG="$log" CIVET_UPDATE_ENDPOINT="$1" \
        CIVET_CIVETD="$work/no-civetd" \
        "$exe" >>"$work/app.log" 2>&1 &
    local pid=$!
    for _ in $(seq 600); do kill -0 "$pid" 2>/dev/null || return 0; sleep 0.1; done
    kill "$pid" 2>/dev/null || true
    fail "the app (pid $pid) did not quit"
}

step "tampered feed: N must refuse it"
run_n "$base/tampered/latest.json"
grep -q "download rejected: the update's signature is not valid" "$log" || fail "no rejection in $log"
[ "$(plist_version)" = "$v_n" ] || fail "the bundle changed after a rejected update"
codesign --verify --strict "$app" || fail "the bundle's signature broke"
echo "rejected; still $v_n"

step "good feed: N must update itself to N+1 and relaunch"
run_n "$base/latest.json"
grep -q "installed $v_next at $app" "$log" || fail "no install in $log"
[ "$(plist_version)" = "$v_next" ] || fail "Info.plist still says $(plist_version)"
codesign --verify --strict --verbose=1 "$app" || fail "the installed bundle's signature is broken"
# The relaunched instance (started once N quit) checks, finds nothing newer, quits.
for _ in $(seq 300); do grep -q "v$v_next\] up to date" "$log" && break; sleep 0.1; done
grep -q "v$v_next\] up to date" "$log" || fail "N+1 did not start (see $log)"
# ... from the swapped bundle, on the rehearsal's state dir (CIVET_* carried over).
grep -q "v$v_next\] running $v_next from $exe; state dir $work/state;" "$log" \
    || fail "N+1 did not run from the swapped bundle on $work/state"
leftovers=$(find "$install" -mindepth 1 -maxdepth 1 ! -name Civet.app)
[ -z "$leftovers" ] || fail "left next to the bundle: $leftovers"

step "log"
cat "$log"
echo
echo "REHEARSAL PASSED: $v_n rejected a tampered $v_next, then updated itself to $v_next and relaunched."
echo "Work folder: $work"
