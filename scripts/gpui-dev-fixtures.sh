#!/usr/bin/env bash
# Fixtures for hidden runs of the GPUI app (crates/civet-app): a scratch
# state dir with a local civetd, a git repo with worktrees and uncommitted
# changes, a shell pane and a fake agent pane, and the host saved so the app
# reconnects at start. Nothing outside SCRATCH is read or written (the
# WebKit import looks at SCRATCH/webkit, which stays empty).
#
#   scripts/gpui-dev-fixtures.sh SCRATCH          # set up (idempotent: wipes SCRATCH first)
#   scripts/gpui-dev-fixtures.sh SCRATCH --empty  # state dir only: first-run connect screen
#   scripts/gpui-dev-fixtures.sh SCRATCH --stop   # stop SCRATCH's daemon
#
# Then run the app hidden with the printed environment, e.g.
#   env $(cat SCRATCH/env) CIVET_DEV_INPUT=SCRATCH/input target/debug/civet-app
# The daemon outlives the app; find it with `pgrep -f SCRATCH/state`.
set -euo pipefail

cd "$(dirname "$0")/.."
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"

scratch="${1:?usage: $0 SCRATCH [--empty|--stop]}"
mode="${2:-full}"
case "$scratch" in
    /*) ;;
    *) scratch="$PWD/$scratch" ;;
esac
state="$scratch/state"
bin="$PWD/target/debug"
cli=("$bin/civet-cli" --local --civetd "$bin/civetd" --state-dir "$state")

stop_daemon() {
    # Only this scratch dir's daemon.
    pkill -f "$state" 2>/dev/null || true
    for _ in $(seq 50); do
        pgrep -f "$state" >/dev/null || return 0
        sleep 0.1
    done
}

if [ "$mode" = "--stop" ]; then
    stop_daemon
    exit 0
fi

cargo build -q -p civetd --bins
cargo build -q -p civet-app --features screenshot,dev-hooks

stop_daemon
rm -rf "$scratch"
mkdir -p "$state/desktop" "$scratch/webkit" "$scratch/repos"

cat >"$scratch/env" <<EOF
CIVET_STATE_DIR=$state
CIVET_WEBKIT_DIR=$scratch/webkit
CIVET_CIVETD=$bin/civetd
CIVET_DEV_BACKGROUND=1
CIVET_NO_UPDATE_CHECK=1
EOF

if [ "$mode" = "--empty" ]; then
    echo "$scratch: empty state (connect screen); env in $scratch/env"
    exit 0
fi

# A repository with history, two branch worktrees and uncommitted changes.
repo="$scratch/repos/demo"
git init -q -b main "$repo"
git -C "$repo" config user.email dev@example.invalid
git -C "$repo" config user.name "Civet Dev"
mkdir -p "$repo/src"
printf '# demo\n\nA fixture repository.\n' >"$repo/README.md"
printf 'fn main() {\n    println!("hello");\n}\n' >"$repo/src/main.rs"
git -C "$repo" add -A
git -C "$repo" commit -q -m "Initial commit"
printf 'pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n' >"$repo/src/lib.rs"
git -C "$repo" add -A
git -C "$repo" commit -q -m "Add lib"
printf '\nUncommitted line.\n' >>"$repo/README.md"
printf 'scratch\n' >"$repo/notes.txt"

# New panes (⌘T, splits) run /bin/sh with a neutral prompt, not the login
# shell's (which names the machine and user). The daemon, started by the
# first civet-cli call below, passes these to its shells.
printf "PS1='\$ '\n" >"$scratch/shrc"
export SHELL=/bin/sh ENV="$scratch/shrc"

json() { python3 -I -c "import json,sys; d=json.load(sys.stdin); print($1)"; }

repo_id=$("${cli[@]}" add-repo "$repo" | json 'd["id"]')
"${cli[@]}" new-worktree "$repo_id" NO-TICKET/fix-flaky-test >/dev/null
"${cli[@]}" new-worktree "$repo_id" feature/tabs >/dev/null
worktrees=$("${cli[@]}" worktrees "$repo_id")
wt_of() { echo "$worktrees" | json "[w['id'] for w in d if w['branch']=='$1'][0]"; }
main_wt=$(wt_of main)
fix_wt=$(wt_of NO-TICKET/fix-flaky-test)
fix_path=$(echo "$worktrees" | json "[w['path'] for w in d if w['branch']=='NO-TICKET/fix-flaky-test'][0]")
printf 'pub fn flaky() -> bool {\n    true\n}\n' >"$fix_path/src/flaky.rs"

# A shell in main; a fake agent (prints like Claude Code, then waits) in
# the fix worktree.
"${cli[@]}" spawn --worktree "$main_wt" --title "zsh" -- /bin/sh -c \
    'printf "\033[32mdemo\033[0m on \033[35mmain\033[0m\n$ ls\nREADME.md  notes.txt  src\n$ "; exec sleep 86400' \
    >/dev/null
"${cli[@]}" spawn --worktree "$fix_wt" --agent claude --title "Fix the flaky test" -- /bin/sh -c \
    'printf "\033[38;5;173m✻\033[0m Welcome to Claude Code\n\n> Fix the flaky test in src/flaky.rs\n\n\033[38;5;173m⏺\033[0m Reading src/flaky.rs…\n"; exec sleep 86400' \
    >/dev/null

# The host, saved: the app reconnects it at start.
printf '[{"hostId":"local","target":{"kind":"local"},"transport":"auto"}]\n' \
    >"$state/desktop/hosts.json"

echo "$scratch: repo $repo_id, worktrees main=$main_wt fix=$fix_wt; env in $scratch/env"
