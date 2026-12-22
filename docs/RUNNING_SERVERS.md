# Running servers

Part of the threads view (Settings → General → "Experimental: threads
view"). One thread at a time is **live** in your browser:

- its **backend** runs in the thread's worktree, on the thread's machine;
- **sync** copies that worktree one way to the project's original checkout on
  this Mac ([Mutagen](https://mutagen.io), `brew install mutagen-io/mutagen/mutagen`);
- the **UI** runs on this Mac, in that checkout.

Set the commands up in Settings → Projects → Servers…, then use the title
bar's Run pill or ⌥R. Switching to another thread moves the backend and the
sync; the UI keeps running and reloads. A server on another machine is
forwarded to the same port here. The port in the settings is the one Civet
waits for; when a server opens another one, the panel offers to use that.
The servers and the sync outlive the app; Stop ends them, as does removing
the worktree or turning the threads view off.

## What a sync does to the original checkout

It makes the checkout a mirror of the worktree (`one-way-replica`): files that
aren't in the worktree are deleted there, and edits made there are undone.
Left alone: `.git`, submodules and other repositories and linked worktrees
inside it, whatever git ignores there, and the project's Skip list (without
exceptions: `!` patterns do nothing). A thread's changes in a submodule
therefore don't reach the UI.

Before a sync starts, Civet compares the checkout with what the last sync left
in it (else with its commit). Anything else is your edit: it names the files
and offers to stash them (`git stash list`: "Civet: before running …"). Git
LFS files that were downloaded count as unchanged, with or without git-lfs
here. The check writes nothing to the repository.

The files stay after Stop. `git restore . && git clean -fd` in the checkout
goes back to its commit, and deletes every untracked file.

## Mutagen

Civet only touches its own sessions (label `civet-checkout`), and refuses to
start one where a session of yours uses the same directory. "Use my
mutagen.yml" also applies the `sync.defaults` of the checkout's
`mutagen.yml`; named sessions in that file aren't supported, and the Skip list
isn't used. Remote worktrees are reached with your ssh config. If its
entry forwards ports (`LocalForward`), Mutagen's connection takes them on this
Mac: Civet won't sync over one that takes a server's port. Add an entry for
the same machine with `ClearAllForwardings yes`, and name it as the sync's SSH
host in Servers…. Also, a host saved
with extra ssh arguments needs them in `~/.ssh/config` for Mutagen.

## Code

`civet-client`'s `checkout_sync` (Mutagen and git), and in `civet-app`
`logic/servers.rs`, `models/servers.rs`, `views/servers.rs` and
`views/servers_editor.rs`.
