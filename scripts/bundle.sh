#!/usr/bin/env bash
# Build Civet.app (the GPUI app, crates/civet-app) and its release artifacts,
# locally or in CI.
#
#   scripts/bundle.sh                         # this Mac's arch: Civet.app + update tarball in target/bundle/
#   scripts/bundle.sh --arch x86_64 --dmg     # Intel build, plus a DMG
#   scripts/bundle.sh --base-url URL          # also latest.json pointing at URL/<file>
#
# Options:
#   --arch aarch64|x86_64|universal   what to build (default: this Mac's; universal lipos both)
#   --out DIR                          output folder (default target/bundle)
#   --dmg                              also build Civet_<v>_macos-<arch>.dmg (hdiutil)
#   --base-url URL                     write latest.json (needs the updater signature)
#   --notes URL                        latest.json "notes" (default: the base URL)
#   --features LIST                    cargo features (dev-hooks for rehearsals; never for releases)
#   --no-build                         use <target dir>/<triple>/release/civet-app as built already
#   --daemons DIR                      take civetd-<triple> from DIR (release CI: the daemons job's files)
#   --no-daemons                       bundle no daemons (rehearsals only; the app then can't bootstrap hosts)
#   --sign IDENTITY                    codesign identity (default $APPLE_SIGNING_IDENTITY, else "-" = ad-hoc)
#   --notarize                         notarize + staple (needs a Developer ID identity and
#                                      NOTARY_PROFILE, or APPLE_ID + APPLE_PASSWORD + APPLE_TEAM_ID)
#
# Without --daemons / --no-daemons the daemons are built with
# scripts/build-remote.sh (both Linux musl targets and the app's Mac triple(s)).
#
# Environment:
#   TAURI_SIGNING_PRIVATE_KEY (+ _PASSWORD), or TAURI_SIGNING_PRIVATE_KEY_PATH:
#       the updater's minisign key; when set, the .app.tar.gz gets its .sig
#       (crates/civet-update-signer: the `tauri signer sign --app-version <v>`
#       format installed apps, Tauri and GPUI, verify), checked against
#       CIVET_UPDATER_SIGNING_PUBKEY (default: the updater key the build trusts;
#       the old key for a release that rotates it; a CIVET_ALLOW_NO_UPDATER=1
#       build trusts none, so any key signs it unless that variable is set)
#   CIVET_UPDATER_PUBKEY: build with this updater public key instead of the
#       production one (local rehearsals with a throwaway key ONLY)
#   CIVET_COMMIT / CIVET_COMMIT_DATE: shown in the About window (default: git HEAD)
#
# Outputs (in --out): Civet.app, Civet_<v>_macos-<arch>.app.tar.gz (+ .sig),
# Civet_<v>_macos-<arch>.app.zip, [.dmg], [latest.json], SHA256SUMS.
# Nothing is uploaded. See docs/RELEASING.md.
set -euo pipefail

cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

usage() { sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }
die() { echo "error: $*" >&2; exit 1; }
step() { echo "==> $*"; }

host_arch=$(uname -m)
[ "$host_arch" = arm64 ] && host_arch=aarch64
arch=$host_arch
out=target/bundle
dmg=0
base_url=""
notes=""
features=""
build=1
daemons=""
no_daemons=0
identity="${APPLE_SIGNING_IDENTITY:--}"
notarize=0
while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?}; shift ;;
        --out) out=${2:?}; shift ;;
        --dmg) dmg=1 ;;
        --base-url) base_url=${2:?}; shift ;;
        --notes) notes=${2:?}; shift ;;
        --features) features=${2:?}; shift ;;
        --no-build) build=0 ;;
        --daemons) daemons=${2:?}; shift ;;
        --no-daemons) no_daemons=1 ;;
        --sign) identity=${2:?}; shift ;;
        --notarize) notarize=1 ;;
        -h|--help) usage ;;
        *) echo "unknown argument: $1" >&2; usage 1 ;;
    esac
    shift
done
case "$arch" in
    universal) triples=(aarch64-apple-darwin x86_64-apple-darwin) ;;
    aarch64) triples=(aarch64-apple-darwin) ;;
    x86_64) triples=(x86_64-apple-darwin) ;;
    *) die "--arch must be aarch64, x86_64 or universal" ;;
esac
[ -n "$identity" ] || identity=-
if [ "$notarize" = 1 ] && [ "$identity" = - ]; then
    die "--notarize needs a Developer ID signing identity (--sign or APPLE_SIGNING_IDENTITY)"
fi
[ -z "$daemons" ] || [ "$no_daemons" = 0 ] || die "--daemons and --no-daemons exclude each other"

version=$(scripts/check-version.sh)
name="Civet_${version}_macos-${arch}"
step "Civet $version ($arch) -> $out"
if [ -n "${CIVET_UPDATER_PUBKEY:-}" ]; then
    echo "WARNING: CIVET_UPDATER_PUBKEY is set: this build trusts a NON-PRODUCTION updater key." >&2
    echo "WARNING: it is for local rehearsals only and must never be published." >&2
fi
[ -z "$features" ] || echo "note: cargo features: $features (not a release build)" >&2
[ "$no_daemons" = 0 ] || echo "note: --no-daemons: the bundle carries no civetd (not a release build)" >&2

# --- build -------------------------------------------------------------------
# macOS 11 is the oldest supported system (LSMinimumSystemVersion).
export MACOSX_DEPLOYMENT_TARGET=11.0
# The About window's commit and date (updater::BUILD_COMMIT).
if [ -z "${CIVET_COMMIT:-}" ]; then
    CIVET_COMMIT=$(git rev-parse HEAD 2>/dev/null || true)
fi
if [ -z "${CIVET_COMMIT_DATE:-}" ] && [ -n "$CIVET_COMMIT" ]; then
    CIVET_COMMIT_DATE=$(git show -s --format=%cI "$CIVET_COMMIT" 2>/dev/null || true)
fi
export CIVET_COMMIT CIVET_COMMIT_DATE
target_dir=${CARGO_TARGET_DIR:-target}
bins=()
for triple in "${triples[@]}"; do
    if [ "$build" = 1 ]; then
        rustup target list --installed | grep -qx "$triple" || rustup target add "$triple"
        step "cargo build --release --target $triple"
        cargo build --release --locked -p civet-app --target "$triple" ${features:+--features "$features"}
    fi
    bin="$target_dir/$triple/release/civet-app"
    [ -x "$bin" ] || die "$bin is missing (build it, or drop --no-build)"
    bins+=("$bin")
done

# --- daemons -----------------------------------------------------------------
# Civet.app/Contents/Resources/civet-dist: civetd for both Linux remotes and
# this app's Mac(s); the app refuses a daemon of another version.
dist_targets=(x86_64-unknown-linux-musl aarch64-unknown-linux-musl "${triples[@]}")
staged=""
if [ "$no_daemons" = 0 ]; then
    if [ -z "$daemons" ]; then
        daemons="$target_dir/civet-dist-bundle"
        step "civetd for ${dist_targets[*]} (scripts/build-remote.sh)"
        scripts/build-remote.sh --out "$daemons" "${dist_targets[@]}"
    fi
    staged=$daemons
fi

mkdir -p "$out"
# Only what this script writes; never anything else in --out.
rm -rf "$out/Civet.app" "$out/dmg-staging"
rm -f "$out"/Civet_*_macos-*.{app.tar.gz,app.tar.gz.sig,app.zip,dmg} "$out/latest.json" "$out/SHA256SUMS"

# --- Civet.app -----------------------------------------------------------------
app="$out/Civet.app"
step "assemble $app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
# CFBundleExecutable is the Tauri app's binary name (see src/bundle.rs).
exe="$app/Contents/MacOS/civet-desktop"
if [ "${#bins[@]}" -gt 1 ]; then
    lipo -create -output "$exe" "${bins[@]}"
else
    cp "${bins[0]}" "$exe"
fi
chmod 755 "$exe"
lipo -info "$exe"
sed "s/@VERSION@/$version/g" crates/civet-app/bundle/Info.plist > "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
cp crates/civet-app/bundle/icon.icns "$app/Contents/Resources/icon.icns"
plist_version=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist")
[ "$plist_version" = "$version" ] || die "Info.plist version $plist_version != $version"
trusted_pubkey=${CIVET_UPDATER_PUBKEY:-}
if [ -z "$trusted_pubkey" ]; then
    # A release build trusts the production updater key (updater::PRODUCTION_PUBKEY).
    pubkey=$(sed -n 's/^pub const PRODUCTION_PUBKEY: &str = "\([A-Za-z0-9+\/=]*\)";$/\1/p' crates/civet-app/src/updater/mod.rs)
    [ -n "$pubkey" ] || die "PRODUCTION_PUBKEY not found in crates/civet-app/src/updater/mod.rs"
    trusted_pubkey=$pubkey
    if grep -aqF " (updater)" "$exe"; then
        grep -aqF "$pubkey" "$exe" || die "$exe does not carry the production updater key"
    elif [ "${CIVET_ALLOW_NO_UPDATER:-0}" = 1 ]; then
        echo "warning: $exe has no updater linked in (updater::init is not called):" \
            "this build could never update itself" >&2
        # It trusts no key, so there is none to check the signing key against
        # (local tests sign it with a throwaway key).
        trusted_pubkey=
    else
        # Shipping it would strand every install on this version.
        die "$exe has no updater linked in (is updater::init called at launch?);" \
            "CIVET_ALLOW_NO_UPDATER=1 builds it anyway, for local tests only"
    fi
fi

if [ -n "$staged" ]; then
    res="$app/Contents/Resources/civet-dist"
    mkdir -p "$res"
    for t in "${dist_targets[@]}"; do
        f="$staged/civetd-$t"
        [ -f "$f" ] || die "missing $f"
        v=$(perl -0777 -ne 'print $1 if /\0CIVETD_VERSION=([^\0]{1,64})\0/' "$f")
        [ "$v" = "$version" ] || die "$f is civetd '$v', expected $version"
        install -m 755 "$f" "$res/civetd-$t"
    done
    ls -l "$res"
fi
# Extended attributes (quarantine, provenance) would break the seal or end up in the tarball.
xattr -cr "$app"

# --- codesign / notarize -----------------------------------------------------
# Hardened runtime, no entitlements: as the Tauri app was signed. The Mac
# daemons are Mach-O, so notarization needs them signed too: an ad-hoc one
# (a local build) gets the identity; one the release's daemons job already
# signed with a Developer ID is kept as is (the same file as the standalone
# download).
sign_flags=(--force --options runtime)
[ "$identity" = - ] || sign_flags+=(--timestamp)
if [ -n "$staged" ] && [ "$identity" != - ]; then
    for t in "${triples[@]}"; do
        f="$app/Contents/Resources/civet-dist/civetd-$t"
        if codesign -dv "$f" 2>&1 | grep -q 'Signature=adhoc'; then
            step "codesign $f"
            codesign "${sign_flags[@]}" --sign "$identity" "$f"
        fi
    done
fi
if [ "$identity" = - ]; then
    step "codesign (ad-hoc)"
else
    step "codesign (Developer ID)"
fi
codesign "${sign_flags[@]}" --sign "$identity" "$app"
codesign --verify --strict --verbose=2 "$app"

notarize() { # <file>
    if [ -n "${NOTARY_PROFILE:-}" ]; then
        xcrun notarytool submit "$1" --keychain-profile "$NOTARY_PROFILE" --wait
    else
        : "${APPLE_ID:?APPLE_ID, APPLE_PASSWORD and APPLE_TEAM_ID (or NOTARY_PROFILE) are needed to notarize}"
        xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --password "${APPLE_PASSWORD:?}" \
            --team-id "${APPLE_TEAM_ID:?}" --wait
    fi
}
if [ "$notarize" = 1 ]; then
    step "notarize Civet.app"
    ditto -c -k --keepParent "$app" "$out/notarize.zip"
    notarize "$out/notarize.zip"
    rm -f "$out/notarize.zip"
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
fi

# --- updater tarball + zip -----------------------------------------------------
# The layout tauri-plugin-updater (installed Tauri builds) and kit::updater
# unpack: one top-level Civet.app/ folder (its name is dropped), no
# AppleDouble (._*) files (they would land inside the bundle and break its seal).
step "$name.app.tar.gz"
tgz="$out/$name.app.tar.gz"
COPYFILE_DISABLE=1 tar --no-mac-metadata --no-xattrs -czf "$tgz" -C "$out" Civet.app
if tar -tzf "$tgz" | grep -Ev '^Civet\.app(/|$)' | grep -q .; then
    die "$tgz has entries outside Civet.app/"
fi
if tar -tzf "$tgz" | grep -q '/\._'; then
    die "$tgz has AppleDouble (._) entries"
fi
ditto -c -k --keepParent "$app" "$out/$name.app.zip"

if [ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ] || [ -n "${TAURI_SIGNING_PRIVATE_KEY_PATH:-}" ]; then
    step "updater signature (civet-update-signer sign --app-version $version)"
    # The Tauri CLI's `signer sign` format, from the same environment
    # variables; it refuses a key whose public key installed apps don't trust.
    signing_pubkey=${CIVET_UPDATER_SIGNING_PUBKEY:-$trusted_pubkey}
    pubkey_args=()
    if [ -n "$signing_pubkey" ]; then
        pubkey_args=(--pubkey "$signing_pubkey")
    else
        echo "note: no updater key to check the signing key against (CIVET_ALLOW_NO_UPDATER=1)" >&2
    fi
    # (${a[@]+...}: bash 3.2 calls an empty array unbound under set -u.)
    cargo run --release --locked -q -p civet-update-signer -- sign --app-version "$version" \
        ${pubkey_args[@]+"${pubkey_args[@]}"} "$tgz" >/dev/null
    [ -s "$tgz.sig" ] || die "no signature written to $tgz.sig"
else
    echo "note: no TAURI_SIGNING_PRIVATE_KEY: the update tarball is not signed (no .sig, no latest.json)" >&2
fi

# --- DMG -----------------------------------------------------------------------
if [ "$dmg" = 1 ]; then
    step "$name.dmg"
    staging="$out/dmg-staging"
    mkdir -p "$staging"
    ditto "$app" "$staging/Civet.app"
    ln -s /Applications "$staging/Applications"
    hdiutil create -quiet -volname Civet -srcfolder "$staging" -ov -format UDZO "$out/$name.dmg"
    rm -rf "$staging"
    if [ "$identity" != - ]; then
        codesign --force --timestamp --sign "$identity" "$out/$name.dmg"
    fi
    if [ "$notarize" = 1 ]; then
        notarize "$out/$name.dmg"
        xcrun stapler staple "$out/$name.dmg"
    fi
fi

# --- latest.json ---------------------------------------------------------------
if [ -n "$base_url" ]; then
    case "$arch" in universal) archs="aarch64 x86_64" ;; *) archs=$arch ;; esac
    ARCHS=$archs scripts/latest-json.sh "$out" "$version" "$base_url" "${notes:-$base_url}" > "$out/latest.json"
    step "latest.json"
    cat "$out/latest.json"
fi

(
    cd "$out"
    files=(Civet_*_macos-*)
    if [ -f latest.json ]; then files+=(latest.json); fi
    shasum -a 256 -- "${files[@]}" > SHA256SUMS
)
step "done"
ls -l "$out"
