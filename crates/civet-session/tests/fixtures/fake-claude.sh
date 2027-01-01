#!/bin/sh
# A stand-in for `claude` that speaks just enough of its stream-json protocol
# (docs/CHAT.md) for the chat tests. What a message says decides what happens;
# see the cases below. Without -p it plays the terminal UI: it adds a line to
# the session's transcript and waits to be killed (or for a line of input).
#
# Everything it is started with and told goes to $FAKE_LOG.

say() { printf '%s\n' "$1"; }
log() { [ -z "$FAKE_LOG" ] || printf '%s\n' "$1" >>"$FAKE_LOG"; }

log "args $*"
log "env pane=$CIVET_PANE_ID status=$CIVET_STATUS_FILE worktree=$CIVET_WORKTREE port=${CIVET_PORT:+set}"

headless= session= mode=default
while [ $# -gt 0 ]; do
  case "$1" in
    -p) headless=1 ;;
    --session-id | --resume) session=$2; shift ;;
    --permission-mode) mode=$2; shift ;;
  esac
  shift
done

if [ -z "$headless" ]; then
  dir=$CLAUDE_CONFIG_DIR/projects/fake
  mkdir -p "$dir"
  say '{"type":"user","timestamp":"2026-10-28T03:13:15Z","message":{"content":"from the terminal"}}' >>"$dir/$session.jsonl"
  say '{"type":"assistant","timestamp":"2026-10-28T03:13:16Z","message":{"content":[{"type":"text","text":"seen there"}]}}' >>"$dir/$session.jsonl"
  echo "terminal ui"
  read -r _
  exit 0
fi

init() { say "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"$session\",\"model\":\"claude-fake-1\",\"permissionMode\":\"$mode\",\"claude_code_version\":\"0.0\"}"; }
block() { say "{\"type\":\"assistant\",\"message\":{\"content\":[$1]}}"; }
text() { block "{\"type\":\"text\",\"text\":\"$1\"}"; }
delta() { say "{\"type\":\"stream_event\",\"event\":{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"$1\"}}}"; }
result() { say "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"duration_ms\":5,\"total_cost_usd\":0.01,\"result\":\"$1\"}"; }
tool() { block "{\"type\":\"tool_use\",\"id\":\"$1\",\"name\":\"$2\",\"input\":$3}"; }
tool_done() { say "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"$1\",\"content\":\"$2\"}]}}"; }
ask() { say "{\"type\":\"control_request\",\"request_id\":\"$1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"$2\",\"tool_use_id\":\"$1\",\"input\":$3,\"permission_suggestions\":[{\"type\":\"setMode\",\"mode\":\"acceptEdits\",\"destination\":\"session\"}]}}"; }
reply() { say "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$1\",\"response\":$2}}"; }

case "$session" in
  gone*)
    say '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found"],"startup_failure_reason":"resume_target_not_found"}'
    exit 1
    ;;
esac

waiting=
while IFS= read -r line; do
  log "$line"
  case "$line" in
    *'"subtype":"initialize"'*)
      reply init '{"models":[{"value":"default","displayName":"Default","resolvedModel":"claude-fake-1","supportsAutoMode":true},{"value":"small","displayName":"Small","resolvedModel":"claude-fake-2"}],"commands":[{"name":"compact","description":"Compact","argumentHint":""}],"account":{"subscriptionType":"Claude Fake"}}'
      ;;
    *'"subtype":"get_context_usage"'*) reply context '{"totalTokens":1000,"maxTokens":200000}' ;;
    *'"subtype":"generate_session_title"'*)
      id=${line#*'"request_id":"'}
      case "$line" in *'name me'*) reply "${id%%'"'*}" '{"title":"A good name"}' ;; esac
      ;;
    *'"subtype":"set_model"'*) reply model '{"model":"claude-fake-2"}' ;;
    *'"subtype":"set_permission_mode"'*)
      mode=${line#*'"mode":"'}
      mode=${mode%%'"'*}
      reply mode "{\"mode\":\"$mode\"}"
      ;;
    *'"subtype":"interrupt"'*)
      if [ "$waiting" != stuck ]; then
        waiting=
        reply interrupt '{}'
        say '{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"aborted_streaming"}'
      fi
      ;;
    *'"behavior":"allow"'*) tool_done t1 allowed; text "went ahead"; result "went ahead" ;;
    *'"behavior":"deny"'*) tool_done t1 refused; text "left it"; result "left it" ;;
    *'"type":"user"'*)
      if [ -n "$waiting" ]; then
        uuid=${line#*'"uuid":"'}
        uuid=${uuid%%'"'*}
        say "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$uuid\",\"state\":\"queued\"}"
        say "{\"type\":\"command_lifecycle\",\"command_uuid\":\"$uuid\",\"state\":\"started\"}"
        waiting=
        text steered
        result steered
        continue
      fi
      case "$line" in
        *'"content":"/clear"'*)
          say '{"type":"conversation_reset","new_conversation_id":"c1","trigger":"clear"}'
          session=cleared-1
          init
          result ""
          continue
          ;;
      esac
      init
      case "$line" in
        *'please wait'*) waiting=1 ;;
        *'be stuck'*) waiting=stuck ;;
        *'/rename'*)
          say '{"type":"system","subtype":"session_title_changed","title":"My own"}'
          result renamed
          ;;
        *'write it'*)
          tool t1 Write '{"file_path":"/x","content":"1"}'
          ask t1 Write '{"file_path":"/x","content":"1"}'
          ;;
        *'question'*)
          q='{"questions":[{"question":"Colour?","header":"Colour","multiSelect":false,"options":[{"label":"Red","description":""},{"label":"Blue","description":""}]}]}'
          tool t1 AskUserQuestion "$q"
          ask t1 AskUserQuestion "$q"
          ;;
        *'make a plan'*)
          tool t1 ExitPlanMode '{"plan":"# Plan"}'
          ask t1 ExitPlanMode '{"plan":"# Plan"}'
          ;;
        *'crash'*)
          echo "something broke" >&2
          exit 3
          ;;
        *'in background'*)
          say '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","description":"server","start_time":5}]}'
          text started
          result started
          ;;
        *'end background'*)
          say '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
          text ended
          result ended
          ;;
        *'junk'*)
          say 'not json at all'
          say '{"type":"from_the_future","x":[1,2]}'
          text fine
          result fine
          ;;
        *)
          say '{"type":"stream_event","event":{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}}'
          delta "Hel"
          delta "lo"
          text Hello
          result Hello
          ;;
      esac
      ;;
  esac
done
