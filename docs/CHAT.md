# Native agent chat

Civet's own chat for Claude threads: `civetd` runs the user's installed,
unmodified `claude` headless and the app draws the conversation natively. No
terminal, no Agent SDK, no direct API calls. Codex keeps running in a
terminal; the wire types name no provider, so it can join later through
`codex app-server`.

## Rules

- **Credentials are Claude's own.** Civet never reads, stores, proxies or
  asks for them. Signed out is an error the CLI reports; the app then offers
  a terminal running Claude's own login. Of the `account` the CLI describes,
  only the plan's name is kept.
- The user's normal settings, CLAUDE.md, MCP servers, skills and hooks load.
- Unknown messages, fields and tools never break a session.
- One process per session: a chat and a terminal never run the same one.

## A chat is a pane

A chat shares the `PaneId` space with terminals: a pane whose `size` is 0x0
(`PaneInfo::is_chat`) and that has no screen. Tabs, threads, unread, snooze,
archive, names, the prompt queue, activity and `civet handoff` all key off
panes and keep working. Pane requests on a chat:

| Request | On a chat |
|---|---|
| `ListPanes`, `PaneCreated`, `PaneClosed`, `PaneTitle`, `AgentStatus`, `PromptQueue` | as for any pane |
| `KillPane` | ends the process and deletes Civet's copy of the history |
| `SendPrompt`, `QueuePrompt` | sends a message; queued ones go when the turn ends |
| `ResizePane` | ignored |
| `SubscribePane`, `FetchScrollback`, `SetAgentStatus` | `Unsupported` |

Clients older than `CHAT_MIN_CLIENT_VERSION` are never told about chats: the
daemon leaves them out of `ListPanes` and of events. Apps check
`CHAT_MIN_DAEMON_VERSION` and start Claude in a terminal on older daemons.

`PaneInfo::exited` stays false for a chat: a chat without a process is
resumed by the next message. A crash is the status `Failed`
(`AgentStatus::Failed`, reported only by chats).

## The process

```
claude [the user's args] -p --input-format stream-json --output-format stream-json
  --verbose --include-partial-messages --permission-prompt-tool stdio
  --forward-subagent-text --thinking-display summarized
  (--session-id <new uuid> | --resume <id>) [--permission-mode plan]
```

It starts through the login shell like a pane, with the same environment
(worktree, port, workspace roots, shims), except `CIVET_STATUS_FILE`: without
it the `claude` shim adds no status hooks, so status has one source, the
protocol. It stays alive between turns. An idle one with no background work
is stopped after 30 minutes and resumed by the next message.

Verified against claude 2.1.358:

| What | Shape |
|---|---|
| Start | `control_request` `initialize` → commands, models, account; `system/init` once per turn |
| Message, images | `user`; content a string, or blocks with base64 `image` |
| Steer | a `user` message during a turn (with a `uuid`) is taken at the next tool boundary: `command_lifecycle` queued → started → completed |
| Allow / deny | `{behavior: allow, updatedInput}` / `{behavior: deny, message}` |
| Always allow | allow + `updatedPermissions`: the request's `permission_suggestions` |
| Question | `can_use_tool` `AskUserQuestion`; allow with `updatedInput.answers = {question: label}` |
| Plan | `can_use_tool` `ExitPlanMode` with `plan`; allowing it leaves plan mode by itself |
| Interrupt | `interrupt`; the turn ends with `result` `error_during_execution`, `terminal_reason: aborted_*`; the process lives on |
| Mode, model | `set_permission_mode {mode}`, `set_model {model}`; mode changes also arrive as `system/status.permissionMode` |
| Context | `get_context_usage` → `totalTokens`, `maxTokens` |
| Compaction | `/compact` as a message; `system/status: compacting`, then `compact_boundary` |
| Clear | `/clear` as a message; `conversation_reset`, then `system/init` with a new session id. The chat drops its items and goes on in that session; the old one can still be resumed |
| Name | `generate_session_title {description, persist}` → `title`, kept in the transcript; `/rename` sends `system/session_title_changed` |
| Background work | `background_tasks_changed` lists it; when it ends Claude starts a turn by itself |
| Resume | `--resume <id>` keeps the id, replays nothing; an unknown id ends with a `result` whose `startup_failure_reason` is `resume_target_not_found`, exit 1 |
| Signed out | an `assistant` message with `error: authentication_failed`, then an `is_error` result |

## Images in a message

A pasted image belongs where it was pasted. `ChatInput::text` has
`[Image #n]` there, `n` counting `files` from 1 (`civet_proto::image_mark`);
files without a mark just go with the message.

- **Composer**: the mark is one unit of the field, drawn as a small picture
  (`views/pasted_images.rs`). Undo, cut and paste move it like a character.
  Dropped and picked files stay chips above the text.
- **To the agent**: the content is cut after each mark and the image block
  put there; the mark stays, so the text can name the image. An image that
  can't be sent (its kind, or over 3.75 MB) is `[Image #n](/its/path)`, as
  everything is for agents in a terminal and in the prompt queue.
- **Transcript**: drawn at its mark, read with `ReadHostFile` and kept small
  (`views/pictures.rs`). One that is gone shows its name.
- Titles and saved drafts leave the marks out: a draft keeps only its words.

## Its title

A headless session gets no name by itself, so the daemon asks for one with
the first message that isn't a command. The message is the title until the
name comes. `/rename` always wins; a title given when starting it stays.
`/clear` begins again.

## Log

The daemon turns the protocol into **items** (a message, a piece of text, a
tool call, a notice, a turn's end) with increasing ids. Every change gives
its item the chat's next revision. `ReadChat {epoch, since, wait_ms}` answers
what changed after `since`, waiting for a change if there is none yet:

- a slow or far client gets fewer, larger answers instead of a backlog;
- reconnecting, a second client and a daemon restart are all the same call
  (`epoch` changes with the daemon, then the answer starts over: `reset`);
- text that only grew is sent as the new tail (`ChatChange::Append`).

`since: 0` answers the newest items; `ReadChatBefore` pages back. Pending
approvals and questions are part of `ChatState`, so they wait for whoever
connects next. A tool's text is clipped to `MAX_CHAT_TEXT_BYTES`, and a chat
keeps `MAX_CHAT_ITEMS`.

On disk: `<state>/chats/<pane>/{meta.json,log.jsonl}` (0700). After a restart
chats come back with the same pane id and `created_at_ms` and no process; a
turn or approval that was open is marked interrupted.

## Resume, and the terminal

`ListChatSessions` lists the sessions Claude keeps for a checkout
(`~/.claude/projects`, as `usage.rs` finds them, or under the
`CLAUDE_CONFIG_DIR` the agent's command sets). `StartChat {resume}` imports
that transcript as history. `OpenChatInTerminal` stops the chat's process and
runs `claude --resume <id>` in a pane; until that pane exits, the chat takes
no messages, and then it re-imports what happened there.

## What only running it showed

- A subagent may start in the background whatever was asked: its call is
  answered at once (`tool_use_result.isAsync`), and it ends with a
  `task_notification` naming the call. Its card runs until then.
- The words of a refusal reach the agent as the tool's result. Sent bare it
  takes them for output, so they are sent as the user's instruction, and the
  card shows them without that preface.
- What "always allow" grants can be several things at once (a command, a
  folder, all edits). Too long for the button, it is written out above it.
- `claude -p` does not ask whether to trust a folder; the terminal UI does.
  A chat starts in a checkout the user added to Civet without that question,
  and "Open in terminal" may show it.

## Starting one

New thread (⌥N) is a page in place of the work area: the chat before its
first message. Only agents with a chat are offered there (`CHAT_AGENTS` in
`views/new_thread.rs`; now Claude). Codex and plain terminals are tabs, and
agents already running in a terminal stay listed as threads. On a host whose
daemon has no chats, the page says that Claude opens in a terminal.

The permission mode picked in a chat is kept (`PrefValues::chat_mode`), and
new and resumed chats start in it: the app adds `--permission-mode` to the
command. Not kept: Plan, which is for the task at hand. Picking Bypass goes
back to what the command says. An on-create step whose own command names a
mode keeps that one, and an Ask always plans.

`--dangerously-skip-permissions` in the user's command wins over any
`--permission-mode` beside it. When a chat has another mode than Bypass, the
daemon passes `--allow-dangerously-skip-permissions` instead: the mode holds,
and Bypass can still be picked.

## What the transcript shows

What the agent says comes first; what it does is a line that opens
(`logic/chat/rows.rs`).

- **A tool call** that went well, or was refused, is closed. While it runs or
  asks, and after it failed or was stopped, a part of its output or diff
  shows (`Fold`). What the user opens or closes stays so, whatever becomes of
  the call. Claude sends a command's output only when it ends, so while one
  runs there is its line and no output yet.
- **Calls in a row** that need no look are one line ("Read 5 files, ran 3
  commands"), with the thoughts between them. Words, messages, subagents and
  calls that failed, were refused or ask stand between groups. A call the
  user had opened opens the group it comes into.
- **Files changed** are listed at a turn's end, with their diffs a click
  away. They are what the edit tools changed, a subagent's too. What commands
  changed isn't known, and the worktree may be shared, so its diff is a
  separate link ("Review worktree") and never counted as the turn's. A turn
  whose start isn't loaded has no list.

## Still for the terminal

Signing in, and what only Claude Code's own UI has (`/config`, `/mcp`
sign-ins, rewinding, …): "Open in terminal", and the chat goes on from there
when that ends. `civet-cli` has no chat commands.

## Trying it against the real claude

Automated tests use `crates/civet-session/tests/fixtures/fake-claude.sh`.
After a new `claude` release, by hand (it uses your login and a little of
your limits):

```sh
CIVET_LIVE_CLAUDE=$(command -v claude) cargo test -p civet-session --test chat live -- --ignored --nocapture
```

Offscreen pictures of every state, light and dark: the `chat_shots` example
of `civet-app` (feature `screenshot`).

## Phases

1. Wire types, gates, client calls.
2. Daemon: engine, parser, persistence, routing, fake-`claude` tests.
3. App: transcript, cards, approvals, composer.
4. App: New Thread, Ask, fallback, resume, terminal, notifications.
5. Live run, screenshots, docs.
