#!/usr/bin/env bash
# End-to-end regression for the preserved sidebar's native client key table.
# The first invocation omits a client to verify newest-real-client discovery.
set -euo pipefail
# On failure, show what the daemon saw: CI runners have no other trace.
diagnose() {
  echo "--- panes"
  tmux -S "$sock" list-panes -a -F '#{session_name}:#{window_index}.#{pane_index} #{pane_id} #{pane_title}' 2>&1 || true
  echo "--- daemon log tail"
  tail -n 40 "$XDG_STATE_HOME/agenmux/daemon.log" 2>/dev/null || true
  echo "--- daemon processes"
  pgrep -fl "agenmux daemon" 2>/dev/null || true
  echo "--- config file"
  cat "$XDG_CONFIG_HOME/agenmux/config.toml" 2>/dev/null || true
  echo "--- daemon trace: keys, sends, reloads, exits"
  grep -E '# key|# send key|@agenmux-reload [0-9]|trace start|event loop|# mutation' \
    "$tmp/daemon-trace.log" 2>/dev/null | tail -n 80 || true
}
trap 'echo "FAIL navigation-key-table: command failed at line $LINENO"; diagnose' ERR

# grep -q exits at the first match, and pipefail turns the writer's EPIPE into a failure
has() { [[ $1 == *"$2"* ]]; }
has_re() { [[ $1 =~ $2 ]]; }
has_line() { [[ $'\n'"$1"$'\n' == *$'\n'"$2"$'\n'* ]]; }
pane_header() {
  tmux -S "$sock" capture-pane -p -t "$1" | sed -n '2p'
}
bottom_hint() {
  local pane=$1 height
  height="$(tmux -S "$sock" display-message -p -t "$pane" '#{pane_height}')"
  tmux -S "$sock" capture-pane -p -t "$pane" | sed -n "$((height - 1))p"
}
top_row() {
  awk '$1 ~ /^%/ { print; exit }' "$tmp/agenmux-rows"
}
viewport_line() {
  sed -n '3p' "$tmp/agenmux-rows"
}
export TERM=xterm

DIR="$(cd "$(dirname "$0")/../.." && pwd)"
. "$DIR/tests/sh/helpers/poll.sh"
BIN="${AGENMUX_BIN:-$DIR/target/release/agenmux}"
[ -x "$BIN" ] || exit 0
command -v tmux >/dev/null || exit 0
command -v expect >/dev/null || exit 0

tmp="$(mktemp -d "${TMPDIR:-/tmp}/agenmux-navigation.XXXXXX")"
# This key-table harness edits row maps directly; keep its runtime files in the
# harness directory. Separate tests cover the per-server default.
export AGENMUX_RUNTIME_DIR="$tmp"
# Never let a developer's application file decide this harness's keys, and
# remap one navigation key so the split-mode hints are proven to come from the
# configured keymap rather than the daemon's protocol defaults.
export XDG_CONFIG_HOME="$tmp/xdg"
export XDG_STATE_HOME="$tmp/state"
mkdir -p "$XDG_CONFIG_HOME/agenmux"
printf '[display]\nshow_all_panes = false\n[tmux_management]\nenabled = false\n[keys.normal]\nup = ["K"]\n' >"$XDG_CONFIG_HOME/agenmux/config.toml"
sock="$tmp/sock"
# Preserve the tabs in pane listings and the glyphs in captured frames even
# when the shell that launched the harness has no UTF-8 locale.
tmux() { command tmux -u "$@"; }
input="$tmp/client-input"
client_pid=''
secondary_pid=''
input_open=0
cleaned=0

cleanup() {
  [ "$cleaned" -eq 0 ] || return
  cleaned=1
  tmux -S "$sock" kill-server 2>/dev/null || true
  if [ "$input_open" -eq 1 ]; then
    exec 9>&-
  fi
  [ -z "$client_pid" ] || wait "$client_pid" 2>/dev/null || true
  [ -z "$secondary_pid" ] || wait "$secondary_pid" 2>/dev/null || true
  # This harness owns the entire mktemp tree, including logs, snapshots
  # and the row maps of panes that vanished before teardown.
  rm -rf -- "$tmp"
}
trap cleanup EXIT
trap 'exit 130' HUP INT TERM

printf '#!/bin/sh\nwhile :; do sleep 10; done\n' >"$tmp/codex"
chmod +x "$tmp/codex"
mkfifo "$input"

TMPDIR="$tmp" tmux -S "$sock" -f /dev/null new-session \
  -d -s navigation -x 120 -y 32 "$tmp/codex"
tmux -S "$sock" new-window -d -t navigation: "$tmp/codex"
tmux -S "$sock" set-option -g @agenmux-bin "$BIN"
tmux -S "$sock" set-option -g @agenmux-width 30
tmux -S "$sock" set-option -g prefix M-a
tmux -S "$sock" set-option -g mouse on
# tmux 3.5 defaults escape-time to 10ms; the FIFO relay then splits arrow
# sequences (ESC [ B) into a lone Escape, so dropdown arrows misfire. A small
# but non-trivial time coalesces them; the wait loops tolerate the ESC delay.
tmux -S "$sock" set-option -g escape-time 250
# The sidebar must behave like a regular pane for the user's root-table
# bindings. This deliberately differs from tmux's defaults so the test proves
# the configured command is inherited rather than hard-coded by the plugin.
tmux -S "$sock" bind-key -n C-l select-pane -R
tmux -S "$sock" bind-key -n M-h if -F '#{E:@editor-pane}' 'send-keys M-h' 'resize-pane -L 3'
tmux -S "$sock" bind-key -n M-l if -F '#{E:@editor-pane}' 'send-keys M-l' 'resize-pane -R 3'

# Attach through a genuine pseudo-terminal and relay test keys from the FIFO.
# Unlike script(1), expect does not require this test's own stdin to be a tty.
expect -f - "$input" "$sock" >"$tmp/script.log" 2>&1 <<'EXPECT' &
log_user 0
set timeout -1
if {$argc != 2} {error "expected input FIFO and socket paths"}
lassign $argv input socket
if {[file pathtype $socket] ne "absolute" || ![file exists $socket]} {error "missing tmux socket"}
spawn tmux -u -N -S $socket attach-session -t navigation
set tmux_spawn $spawn_id
set keys [open $input r]
fconfigure $keys -blocking 0 -buffering none -translation binary
proc relay_key {} {
  set data [read $::keys]
  if {[string length $data] > 0} {
    send -i $::tmux_spawn -raw -- $data
  }
  if {[eof $::keys]} {
    close $::keys
    exit 0
  }
}
fileevent $keys readable relay_key
expect -i $tmux_spawn eof
EXPECT
client_pid=$!
# A failed attach must reach the bounded client check below even if expect
# exited before opening its end of the FIFO.
exec 9<>"$input"
input_open=1

client=''
for _ in $(tries 30); do
  client="$(tmux -S "$sock" list-clients \
    -f '#{?#{m:*control-mode*,#{client_flags}},0,1}' \
    -F '#{client_name}' 2>/dev/null | head -n 1)"
  [ -n "$client" ] && break
  sleep 0.1
done
[ -n "$client" ] || {
  echo "FAIL navigation-key-table: no attached client"
  sed -n '1,20p' "$tmp/script.log"
  exit 1
}

server_pid="$(tmux -S "$sock" display-message -p '#{pid}')"
# No client argument exercises native newest-real-client discovery.
# Key bindings run the engine through tmux: hand them the trace file too.
tmux -S "$sock" set-environment -g AGENMUX_DEBUG "$tmp/daemon-trace.log"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  AGENMUX_DEBUG="$tmp/daemon-trace.log" \
  "$BIN" toggle split

# Native toggle invokes setup, which must preserve the
# user's root binding and install synchronous search delivery before use.
normal_keys="$(tmux -S "$sock" list-keys -T agenmux)"
search_keys="$(tmux -S "$sock" list-keys -T agenmux-search)"
settings_keys="$(tmux -S "$sock" list-keys -T agenmux-settings-edit)"
sequence_keys="$(tmux -S "$sock" list-keys -T agenmux-sequence)"
has_re "$(tmux -S "$sock" show-option -gqv @agenmux-nav-version)" '^18\.[0-9a-f]{16}$' &&
  has "$normal_keys" 'C-l' &&
  has "$normal_keys" " key 'sequence-67'" &&
  has "$normal_keys" " key 'last'" &&
  has "$normal_keys" " key 'search'" &&
  has "$normal_keys" " key 'settings'" &&
  has "$settings_keys" " key 'text-6A'" &&
  has "$sequence_keys" " key 'sequence-67'" &&
  has "$search_keys" 'text-6A' || {
  echo "FAIL navigation-key-table: native setup contract missing"
  exit 1
}

sidebar=''
first=''
for _ in $(tries 40); do
  sidebar="$(tmux -S "$sock" list-panes -t navigation: \
    -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 == "agenmux" { print $1; exit }')"
  if [ -n "$sidebar" ]; then
    first="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
      sed -n '/❯/p' | head -n 1)"
    [ -n "$first" ] && break
  fi
  sleep 0.1
done
[ -n "$first" ] || {
  echo "FAIL navigation-key-table: sidebar did not render a selection"
  exit 1
}

sidebar_cursor() {
  tmux -S "$sock" capture-pane -p -t "$sidebar" | awk '/❯/ { print NR; exit }'
}

# Send the press, motion and release through the attached client's terminal.
# A resize-pane command does not exercise tmux's mouse key dispatch.
read -r sidebar_left sidebar_width < <(
  tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_left} #{pane_width}'
)
border_x=$((sidebar_left + sidebar_width + 1))
drag_x=$((border_x + 5))
printf '\033[<0;%d;5M\033[<32;%d;5M\033[<32;%d;5M\033[<0;%d;5m' \
  "$border_x" "$((border_x + 1))" "$drag_x" "$drag_x" >&9
for _ in $(tries 30); do
  dragged_width="$(tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_width}')"
  [ "$dragged_width" -gt "$sidebar_width" ] && break
  sleep 0.05
done
read -r drag_focus drag_table < <(
  tmux -S "$sock" display-message -p -c "$client" '#{pane_id} #{client_key_table}'
)
if [ "$dragged_width" -le "$sidebar_width" ] || [ "$drag_focus" != "$sidebar" ] ||
  [ "$drag_table" != agenmux ]; then
  echo "FAIL sidebar border drag: width=$sidebar_width->$dragged_width focus=$drag_focus expected=$sidebar table=$drag_table"
  exit 1
fi
for direction in l h; do
  before_width="$(tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_width}')"
  printf '\033%s' "$direction" >&9
  for _ in $(tries 30); do
    read -r resized_focus resized_table resized_width < <(
      tmux -S "$sock" display-message -p -c "$client" '#{pane_id} #{client_key_table} #{pane_width}'
    )
    [ "$resized_width" != "$before_width" ] && break
    sleep 0.05
  done
  if [ "$resized_focus" != "$sidebar" ] || [ "$resized_table" != agenmux ] ||
    [ "$resized_width" = "$before_width" ]; then
    echo "FAIL Alt-$direction resize: width=$before_width->$resized_width focus=$resized_focus expected=$sidebar table=$resized_table"
    exit 1
  fi
done
# tmux reports the new pane width before the daemon has drawn the new frame.
for _ in $(tries 30); do
  before_resize_navigation="$(sidebar_cursor)"
  [ -n "$before_resize_navigation" ] && break
  sleep 0.05
done
printf 'j' >&9
for _ in $(tries 30); do
  after_resize_down="$(sidebar_cursor)"
  [ -n "$after_resize_down" ] && [ "$after_resize_down" != "$before_resize_navigation" ] && break
  sleep 0.05
done
printf 'K' >&9 # the harness remaps Up from k to K
for _ in $(tries 30); do
  after_resize_up="$(sidebar_cursor)"
  [ "$after_resize_up" = "$before_resize_navigation" ] && break
  sleep 0.05
done
if [ -z "$before_resize_navigation" ] || [ -z "$after_resize_down" ] ||
  [ "$after_resize_down" = "$before_resize_navigation" ] ||
  [ "$after_resize_up" != "$before_resize_navigation" ]; then
  echo "FAIL sidebar resize navigation: before=[$before_resize_navigation] down=[$after_resize_down] up=[$after_resize_up]"
  exit 1
fi
# Wait for reconciliation before restoring the original test width.
for _ in $(tries 30); do
  [ "$(tmux -S "$sock" show-option -gqv @agenmux-width)" = "$resized_width" ] && break
  sleep 0.05
done
tmux -S "$sock" set-option -g @agenmux-width "$sidebar_width"
for _ in $(tries 30); do
  [ "$(tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_width}')" = "$sidebar_width" ] && break
  sleep 0.05
done

pre_reload_hint="$(bottom_hint "$sidebar")"
printf '[display]\nshow_all_panes = false\n[tmux_management]\nenabled = true\n[keys.normal]\nup = ["K"]\n' >"$XDG_CONFIG_HOME/agenmux/config.toml"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" config reload >/dev/null
# The reload reinstalls the key tables itself (the client drops to root until
# the reclaim) and the daemon adopts the settings on its next pass, which the
# hint line shows. Keys sent before all three land in the wrong place.
for _ in $(tries 44); do
  normal_keys="$(tmux -S "$sock" list-keys -T agenmux)"
  sequence_keys="$(tmux -S "$sock" list-keys -T agenmux-sequence)"
  has "$sequence_keys" " key 'sequence-64'" &&
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ] &&
    [ "$(bottom_hint "$sidebar")" != "$pre_reload_hint" ] && break
  sleep 0.05
done
has "$normal_keys" " key 'sequence-64'" &&
  has "$normal_keys" " key 'sequence-72'" &&
  has "$normal_keys" 'switch-client -T agenmux-sequence' &&
  has "$sequence_keys" " key 'sequence-64'" || {
  echo "FAIL navigation-key-table: management sequence tables missing after reload"
  exit 1
}
rename_window="$(tmux -S "$sock" display-message -p -t "$sidebar" '#{window_name}')"
printf 'r' >&9
rename_input=''
for _ in $(tries 40); do
  rename_input="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  has "$rename_input" "${rename_window}▏" && break
  sleep 0.05
done
has "$rename_input" "${rename_window}▏" || {
  echo "FAIL navigation-key-table: r did not open the in-place rename"
  exit 1
}
printf 'x\177' >&9
rename_input=''
for _ in $(tries 40); do
  rename_input="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  has "$rename_input" "${rename_window}▏" && break
  sleep 0.05
done
has "$rename_input" "${rename_window}▏" || {
  echo "FAIL navigation-key-table: inline rename Backspace did not restore current name"
  exit 1
}
printf '\033' >&9
sleep 1
printf 'g' >&9
sleep 0.1
printf 'G' >&9
sleep 1
invalid_sequence_frame="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
invalid_sequence_table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
[ "$invalid_sequence_table" = agenmux ] &&
  ! has "$invalid_sequence_frame" 'returned 2' || {
  echo "FAIL navigation-key-table: invalid continuation leaked an error"
  exit 1
}
# Exercise the real attached client's key tables: `dd` must reach the daemon
# and open the inline confirmation without deleting anything.
windows_before="$(tmux -S "$sock" list-windows -a -F '#{window_id}' | wc -l | tr -d ' ')"
printf 'dd' >&9
delete_prompt=''
for _ in $(tries 40); do
  delete_prompt="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  has_re "$delete_prompt" 'delete (window|pane)\? y/N' && break
  sleep 0.05
done
has_re "$delete_prompt" 'delete (window|pane)\? y/N' || {
  echo "FAIL navigation-key-table: dd did not open inline deletion confirmation"
  exit 1
}
printf '\033' >&9
# A lone Escape sits in tmux for escape-time (500ms before tmux 3.5); wait for
# the cancel to land before touching the key tables again.
for _ in $(tries 40); do
  if [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ] &&
    ! has_re "$(tmux -S "$sock" capture-pane -p -t "$sidebar")" 'delete (window|pane)\? y/N'; then
    break
  fi
  sleep 0.05
done
windows_after="$(tmux -S "$sock" list-windows -a -F '#{window_id}' | wc -l | tr -d ' ')"
[ "$windows_after" = "$windows_before" ] || {
  echo "FAIL navigation-key-table: cancelling dd deleted a window"
  exit 1
}
# `yy` copies the selected agent's pane ID into the tmux buffer and leaves the
# selection and key table where they were.
selection_before="$(tmux -S "$sock" capture-pane -p -t "$sidebar" | sed -n '/❯/p')"
printf 'yy' >&9
copied=''
for _ in $(tries 40); do
  copied="$(tmux -S "$sock" show-buffer 2>/dev/null || true)"
  [ -n "$copied" ] && break
  sleep 0.05
done
copied_pane="${copied#tmux pane }"
[[ $copied =~ ^tmux\ pane\ %[0-9]+$ ]] &&
  [ "$copied_pane" != "$sidebar" ] &&
  [ "$(tmux -S "$sock" display-message -p -t "$copied_pane" '#{pane_id}')" = "$copied_pane" ] &&
  [ "$(tmux -S "$sock" capture-pane -p -t "$sidebar" | sed -n '/❯/p')" = "$selection_before" ] &&
  [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ] || {
  echo "FAIL navigation-key-table: yy copied '$copied' or moved the selection"
  exit 1
}
# `V` + `j` through the client key table selects two agents; `yy` copies both
# and ends the selection. `v` then Escape selects and clears one.
wait_hint() {
  local hint=''
  for _ in $(seq 1 40); do
    hint="$(bottom_hint "$sidebar")"
    if [ -z "${2:-}" ]; then has "$hint" "$1" && return 0; else ! has "$hint" "$1" && return 0; fi
    sleep 0.05
  done
  echo "FAIL navigation-key-table: footer '$hint' ${2:+still }shows '$1'"
  exit 1
}
printf 'gg' >&9
sleep 0.3
printf 'V' >&9
wait_hint '-- RANGE -- 1 selected'
printf 'j' >&9
wait_hint '-- RANGE -- 2 selected'
printf 'yy' >&9
wait_hint 'selected' gone
copied="$(tmux -S "$sock" show-buffer)"
[[ $copied =~ ^tmux\ pane\ %[0-9]+$'\n'tmux\ pane\ %[0-9]+$ ]] || {
  echo "FAIL navigation-key-table: V j yy copied '$copied'"
  exit 1
}
printf 'v' >&9
wait_hint '1 selected'
printf '\033' >&9
wait_hint 'selected' gone
printf '[display]\nshow_all_panes = false\n[tmux_management]\nenabled = false\n[keys.normal]\nup = ["K"]\n' >"$XDG_CONFIG_HOME/agenmux/config.toml"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" config reload >/dev/null
sleep 0.1

table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
initial_focus="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{pane_title}')"
initial_hint="$(bottom_hint "$sidebar")"
inactive_hint_hidden=0
if ! has_re "$initial_hint" 'esc clear|f attention|/ search'; then
  inactive_hint_hidden=1
fi
settings_hint_visible=0
if has "$initial_hint" '? help' && has "$initial_hint" 's settings'; then
  settings_hint_visible=1
fi

# Opening prefix+w from the sidebar zooms that pane while choose-tree is open.
# The temporary full-window width must never be adopted as the user's sidebar
# width by the daemon's border-drag detector.
printf '\033aw' >&9
chooser_open_unzoomed=0
for _ in $(tries 20); do
  chooser_state="$(tmux -S "$sock" display-message -p -t "$sidebar" \
    '#{pane_in_mode}/#{window_zoomed_flag}')"
  if [ "$chooser_state" = 1/0 ]; then
    chooser_open_unzoomed=1
    break
  fi
  sleep 0.05
done
sleep 2.5
printf 'q' >&9
for _ in $(tries 20); do
  chooser_state="$(tmux -S "$sock" display-message -p -t "$sidebar" \
    '#{pane_in_mode}/#{window_zoomed_flag}')"
  [ "$chooser_state" = 0/0 ] && break
  sleep 0.05
done
chooser_width="$(tmux -S "$sock" show-option -gqv @agenmux-width)"

# A configured root-table binding must work from the selected sidebar. C-l
# moves right into the work pane and, because it does not re-enter the plugin
# table, leaves the client in the normal root table.
printf '\014' >&9
ctrl_l_works=0
for _ in $(tries 20); do
  ctrl_l_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  ctrl_l_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  if [ "$ctrl_l_table" = root ] && [ "$ctrl_l_focus" != agenmux ]; then
    ctrl_l_works=1
    break
  fi
  sleep 0.05
done

# Returning to the sidebar with the repeatable prefix Left must stay in its key
# table after tmux resets the repeating client to root once repeat-time expires.
sidebar_focus_works() {
  local focus_table focus_title
  for _ in $(tries 40); do
    focus_table="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{client_key_table}')"
    focus_title="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{pane_title}')"
    [ "$focus_table" = agenmux ] && [ "$focus_title" = agenmux ] && return 0
    sleep 0.05
  done
  echo "sidebar focus: table=$focus_table title=$focus_title" >&2
  return 1
}
back_to_work() {
  printf '\014' >&9
  for _ in $(tries 20); do
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{pane_title}')" != agenmux ] &&
      [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = root ] &&
      return 0
    sleep 0.05
  done
  return 1
}
repeat_left_works=0
printf '\033a\033[D' >&9
# Past tmux's default 500ms repeat-time, when it resets the client to root.
sleep 0.9
sidebar_focus_works && repeat_left_works=1
back_to_work

work="$(tmux -S "$sock" list-panes -t navigation: \
  -F '#{pane_id}	#{pane_title}' |
  awk -F'\t' '$2 != "agenmux" { print $1; exit }')"

# A second real terminal client proves navigation is scoped to the client that
# clicked, even though tmux shares the window's selected pane between viewers.
expect -f - "$sock" >"$tmp/secondary.log" 2>&1 <<'EXPECT' &
log_user 0
set timeout -1
if {$argc != 1} {error "expected a socket path"}
set socket [lindex $argv 0]
if {[file pathtype $socket] ne "absolute" || ![file exists $socket]} {error "missing tmux socket"}
spawn tmux -u -N -S $socket attach-session -t navigation
expect -i $spawn_id eof
EXPECT
secondary_pid=$!
secondary=''
for _ in $(tries 30); do
  secondary="$(tmux -S "$sock" list-clients \
    -f '#{?#{m:*control-mode*,#{client_flags}},0,1}' \
    -F '#{client_name}' 2>/dev/null |
    awk -v primary="$client" '$0 != primary { print; exit }')"
  [ -n "$secondary" ] && break
  sleep 0.1
done
[ -n "$secondary" ] || {
  echo "FAIL navigation-key-table: no secondary attached client"
  exit 1
}

# A missing click-origin client must not guess another viewer and move it.
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" switch-client -c "$secondary" -T root
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$sidebar" 0 ''
sleep 0.1
missing_client_focus="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{pane_id}')"
missing_client_table="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{client_key_table}')"
missing_secondary_table="$(tmux -S "$sock" display-message -p -c "$secondary" \
  '#{client_key_table}')"
missing_client_noop=0
if [ "$missing_client_focus" = "$work" ] &&
  [ "$missing_client_table" = root ] &&
  [ "$missing_secondary_table" = root ]; then
  missing_client_noop=1
fi

# Re-enter through a real open-space coordinate. It must focus the sidebar,
# color its cursor green, and activate navigation only for the clicking client.
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" switch-client -c "$secondary" -T root
pane_height="$(tmux -S "$sock" display-message -p -t "$sidebar" \
  '#{pane_height}')"
empty_click_y=$((pane_height - 1))
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$sidebar" "$empty_click_y" "$client"
empty_click_works=0
empty_click_green=0
for _ in $(tries 40); do
  empty_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  empty_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_id}')"
  secondary_click_table="$(tmux -S "$sock" display-message -p -c "$secondary" \
    '#{client_key_table}')"
  empty_click_cursor="$(tmux -S "$sock" capture-pane -e -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  case "$empty_click_cursor" in
  # the cursor row also carries a state background, so the green may sit a
  # sequence away from the mark
  *$'\033['*'32m'*'❯'*) empty_click_green=1 ;;
  esac
  if [ "$empty_click_table" = agenmux ] &&
    [ "$empty_click_focus" = "$sidebar" ] &&
    [ "$secondary_click_table" = root ] &&
    [ "$empty_click_green" -eq 1 ]; then
    empty_click_works=1
    break
  fi
  sleep 0.05
done
table="$empty_click_table"

# A row can outlive its agent pane until the daemon's next scan. Treat that
# stale record like open space instead of leaving the click dead.
rows_own="$tmp/agenmux-rows-$sidebar"
cp "$rows_own" "$rows_own.saved"
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" select-pane -t "$work"
printf -- '-\n%%999999\t1\t0\n' >"$rows_own"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$sidebar" 1 "$client"
mv "$rows_own.saved" "$rows_own"
stale_click_works=0
for _ in $(tries 20); do
  stale_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  stale_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  if [ "$stale_click_table" = agenmux ] &&
    [ "$stale_click_focus" = agenmux ]; then
    stale_click_works=1
    break
  fi
  sleep 0.05
done

# Header and separator rows are also non-agent locations.
non_agent_locations_work=1
for non_agent_y in 0 1; do
  tmux -S "$sock" switch-client -c "$client" -t "$work"
  tmux -S "$sock" switch-client -c "$client" -T root
  tmux -S "$sock" select-pane -t "$work"
  env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
    "$BIN" click "$sidebar" "$non_agent_y" "$client"
  location_works=0
  for _ in $(tries 20); do
    location_table="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{client_key_table}')"
    location_focus="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{pane_id}')"
    if [ "$location_table" = agenmux ] &&
      [ "$location_focus" = "$sidebar" ]; then
      location_works=1
      break
    fi
    sleep 0.05
  done
  [ "$location_works" -eq 1 ] || non_agent_locations_work=0
done

# An actual agent record keeps the existing one-click direct jump. Pick a row
# outside this window so merely leaving the work pane cannot satisfy the test.
# The daemon rewrites the row map on its own schedule, so a read here can land
# before the second window's agent is in it — retry rather than call that a
# missing row.
valid_row=''
valid_target=''
for _ in $(tries 60); do
  valid_row="$(awk -v work="$work" \
    '$1 ~ /^%/ && $1 != work { print NR; exit }' "$tmp/agenmux-rows")"
  valid_target="$(awk -v work="$work" \
    '$1 ~ /^%/ && $1 != work { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$valid_row" ] && [ -n "$valid_target" ] && break
  sleep 0.05
done
[ -n "$valid_row" ] && [ -n "$valid_target" ] || {
  echo "FAIL navigation-key-table: no cross-window agent row"
  exit 1
}

# Mouse events without a live origin must never guess another client, even
# when their row map still names a valid agent target.
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" switch-client -c "$secondary" -T root
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$sidebar" "$valid_row" ''
sleep 0.1
agent_missing_focus="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{pane_id}')"
agent_missing_primary_table="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{client_key_table}')"
agent_missing_secondary_table="$(tmux -S "$sock" display-message -p \
  -c "$secondary" '#{client_key_table}')"
agent_missing_client_noop=0
if [ "$agent_missing_focus" = "$work" ] &&
  [ "$agent_missing_primary_table" = root ] &&
  [ "$agent_missing_secondary_table" = root ]; then
  agent_missing_client_noop=1
fi

# Likewise, a delayed event from a sidebar pane that has already vanished must
# not jump through a still-valid row map.
vanished_pane='%999998'
vanished_rows="$tmp/agenmux-rows-${vanished_pane#%}"
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -T root
printf '%s\tlive-target\n' "$valid_target" >"$vanished_rows"
tmux -S "$sock" set-option -g @agenmux-on 0
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$vanished_pane" 2 "$client"
tmux -S "$sock" set-option -g @agenmux-on 1
sleep 0.1
vanished_sidebar_focus="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{pane_id}')"
vanished_sidebar_table="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{client_key_table}')"
vanished_sidebar_noop=0
if [ "$vanished_sidebar_focus" = "$work" ] &&
  [ "$vanished_sidebar_table" = root ]; then
  vanished_sidebar_noop=1
fi

valid_click_works=0
valid_click_table=''
valid_click_focus=''
if [ -n "$valid_row" ] && [ -n "$valid_target" ]; then
  tmux -S "$sock" switch-client -c "$client" -t "$work"
  tmux -S "$sock" switch-client -c "$client" -T root
  tmux -S "$sock" select-pane -t "$work"
  env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
    "$BIN" click "$sidebar" "$valid_row" "$client"
  first_click_selects=0
  for _ in $(tries 40); do
    valid_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{client_key_table}')"
    valid_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{pane_id}')"
    selected_row="$(awk -v target="$valid_target" '$1 == target { print NR; exit }' \
      "$tmp/agenmux-rows")"
    cursor_row="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
      awk '/❯/ { print NR; exit }')"
    if [ "$valid_click_table" = agenmux ] &&
      [ "$valid_click_focus" = "$sidebar" ] &&
      [ -n "$selected_row" ] && [ "$cursor_row" = "$selected_row" ]; then
      first_click_selects=1
      break
    fi
    sleep 0.05
  done
  # A single click on the selected record still only selects it.
  reclick_stays=0
  if [ "$first_click_selects" -eq 1 ]; then
    env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
      "$BIN" click "$sidebar" "$selected_row" "$client"
    sleep 0.2
    valid_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{client_key_table}')"
    valid_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{pane_id}')"
    [ "$valid_click_table" = agenmux ] && [ "$valid_click_focus" = "$sidebar" ] &&
      reclick_stays=1
  fi
  # A double click is a press, then tmux's SecondClick on the same record.
  if [ "$reclick_stays" -eq 1 ]; then
    env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
      "$BIN" click "$sidebar" "$selected_row" "$client"
    env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
      "$BIN" click "$sidebar" "$selected_row" "$client" double
    for _ in $(tries 20); do
      valid_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
        '#{client_key_table}')"
      valid_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
        '#{pane_id}')"
      if [ "$valid_click_table" = root ] &&
        [ "$valid_click_focus" = "$valid_target" ]; then
        valid_click_works=1
        break
      fi
      sleep 0.05
    done
  fi
fi

# Restore the sidebar and wait for its writer to publish the observed cursor;
# inactive windows deliberately retain their old frame while not displayed.
valid_location="$(tmux -S "$sock" display-message -p -t "$valid_target" \
  '#{window_index}.#{pane_index}')"
tmux -S "$sock" switch-client -c "$client" -t "$sidebar"
tmux -S "$sock" switch-client -c "$client" -T agenmux
for _ in $(tries 60); do
  table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  restored_cursor="$(tmux -S "$sock" capture-pane -p -t "$sidebar" | sed -n '/❯/p' | head -n 1)"
  [ "$table" = agenmux ] && has "$restored_cursor" " $valid_location " && break
  sleep 0.05
done

control=''
control_flags=''
for _ in $(tries 20); do
  control="$(tmux -S "$sock" show-option -gqv @agenmux-control-client)"
  control_flags="$(tmux -S "$sock" list-clients \
    -f "#{==:#{client_name},$control}" -F '#{client_flags}' 2>/dev/null)"
  has "$control_flags" control-mode && break
  sleep 0.05
done
# `k` is Up, and Up clamps at the top row rather than wrapping, so it can only
# be seen to move the cursor when the cursor is below that row. The earlier
# cross-window click puts it there: the daemon snaps the cursor onto the pane
# the click focused. It samples focus on its own schedule instead of queueing
# it, so wait for the snap rather than assuming it has already landed.
cursor_snapped=0
for _ in $(tries 60); do
  cursor_row="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    awk '/❯/ { print NR; exit }')"
  if [ -n "$cursor_row" ] && [ "$cursor_row" -gt 1 ]; then
    # the row map includes the frame and fixed header placeholders
    cursor_pane="$(sed -n "${cursor_row}p" "$tmp/agenmux-rows" |
      awk '{ print $1 }')"
    [ "$cursor_pane" = "$valid_target" ] && {
      cursor_snapped=1
      break
    }
  fi
  sleep 0.05
done
[ "$cursor_snapped" -eq 1 ] || {
  echo "FAIL navigation-key-table: cursor never reached the clicked row"
  exit 1
}
# Focus/output-triggered scans must not run periodic mirror maintenance and
# misclassify transient layout widths as a user border drag.
picker_width="$(tmux -S "$sock" show-option -gqv @agenmux-width)"
[ "$picker_width" = 30 ] || {
  echo "FAIL navigation-key-table: event scan adopted transient width $picker_width"
  exit 1
}
picker_start="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
  sed -n '/❯/p' | head -n 1)"
printf 'K' >&9
picker_reset="$picker_start"
for _ in $(tries 20); do
  picker_reset="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ -n "$picker_reset" ] && [ "$picker_reset" != "$picker_start" ] && break
  sleep 0.1
done
[ "$picker_reset" != "$picker_start" ] || {
  echo "FAIL navigation-key-table: pre-picker cursor did not move"
  exit 1
}
picker_before="$picker_reset"
printf 'U' >&9
picker_open=0
for _ in $(tries 40); do
  picker_frame="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  has_re "$picker_frame" 'no releases found|↵ switch' &&
    {
      picker_open=1
      break
    }
  sleep 0.05
done
# A click over an agent row while the picker covers the list must focus the
# picker, not jump through it to the sidebar row drawn underneath.
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" select-pane -t "$work"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" click "$sidebar" "$valid_row" "$client"
picker_click_works=0
for _ in $(tries 20); do
  picker_click_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  picker_click_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_id}')"
  picker_click_frame="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  if [ "$picker_click_table" = agenmux ] &&
    [ "$picker_click_focus" = "$sidebar" ] &&
    has_re "$picker_click_frame" 'no releases found|↵ switch'; then
    picker_click_works=1
    break
  fi
  sleep 0.05
done
picker_click_rows=''
picker_click_first=''
if [ "$picker_click_works" -eq 0 ]; then
  picker_click_rows="$(tr '\n' '|' 2>/dev/null <"$tmp/agenmux-rows" || true)"
  picker_click_first="$(printf '%s\n' "$picker_click_frame" | sed -n '1p')"
fi
printf 'q' >&9
picker_reclaimed=0
picker_return=''
for _ in $(tries 60); do
  picker_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  picker_frame="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
  picker_return="$(printf '%s\n' "$picker_frame" | sed -n '/❯/p' | head -n 1)"
  if [ "$picker_table" = agenmux ] && [ -n "$picker_return" ] &&
    ! has_re "$picker_frame" 'no releases found|↵ switch'; then
    picker_reclaimed=1
    break
  fi
  sleep 0.05
done
printf 'j' >&9
second="$picker_return"
for _ in $(tries 30); do
  second="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ -n "$second" ] && [ "$second" != "$picker_return" ] && break
  sleep 0.1
done
table_after_j="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"

printf 'K' >&9
third="$second"
for _ in $(tries 30); do
  third="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ "$third" = "$picker_return" ] && break
  sleep 0.1
done

# Wheel input scrolls an overflowing viewport without moving selection or
# opening an agent. Add temporary agent windows, then remove them before the
# search assertions below.
kill "$secondary_pid" 2>/dev/null || true
wait "$secondary_pid" 2>/dev/null || true
secondary_pid=''
for _ in $(tries 20); do
  real_clients="$(tmux -S "$sock" list-clients \
    -f '#{?#{m:*control-mode*,#{client_flags}},0,1}' -F '#{client_name}' | wc -l)"
  [ "$real_clients" -eq 1 ] && break
  sleep 0.05
done
for i in $(seq 1 40); do
  tmux -S "$sock" new-window -d -t navigation: -n "overflow-$i" "$tmp/codex"
done
for _ in $(tries 80); do
  overflow_agents="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { print length(seen) }' \
    "$tmp/agenmux-scan-cache")"
  [ "$overflow_agents" -gt 32 ] && break
  sleep 0.1
done
scrollbar_frame="$(tmux -S "$sock" capture-pane -p -t "$sidebar")"
scrollbar_map_rows="$(wc -l <"$tmp/agenmux-rows" | tr -d ' ')"
scrollbar_rows=$((scrollbar_map_rows > 3 ? scrollbar_map_rows - 3 : 0))
scrollbar_glyph_rows="$(printf '%s\n' "$scrollbar_frame" |
  awk -v last="$((scrollbar_map_rows - 1))" \
    'NR >= 3 && NR <= last && /[│▐]│$/ { n++ } END { print n + 0 }')"
scrollbar_works=0
if [ "$scrollbar_rows" -gt 0 ] && [ "$scrollbar_glyph_rows" -eq "$scrollbar_rows" ]; then
  scrollbar_works=1
fi
edge_first="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
edge_top="$(top_row)"
printf 'G' >&9
edge_long_list_works=0
for _ in $(tries 30); do
  edge_last="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  edge_last_top="$(top_row)"
  [ -n "$edge_last" ] && [ "$edge_last" != "$edge_first" ] &&
    [ "$edge_last_top" != "$edge_top" ] && break
  sleep 0.05
done
printf 'gg' >&9
for _ in $(tries 30); do
  edge_restored="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  edge_restored_top="$(top_row)"
  if [ -n "$edge_first" ] && [ "$edge_restored" = "$edge_first" ] &&
    [ "$edge_restored_top" = "$edge_top" ]; then
    edge_long_list_works=1
    break
  fi
  sleep 0.05
done
sustained_navigation_works=0
held_start="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
(
  for _ in $(seq 1 60); do
    printf 'j' >&9
    sleep 0.005
  done
) &
held_pid=$!
held_mid="$held_start"
for _ in $(tries 40); do
  held_mid="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$held_mid" ] && [ "$held_mid" != "$held_start" ] && break
  sleep 0.01
done
wait "$held_pid"
printf 'G' >&9
for _ in $(tries 40); do
  held_boundary="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$held_boundary" ] && [ "$held_boundary" = "$edge_last" ] && break
  sleep 0.02
done
sleep 0.25
held_stable="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
(
  for _ in $(seq 1 60); do
    printf 'K' >&9
    sleep 0.005
  done
) &
held_pid=$!
held_up_mid="$held_boundary"
for _ in $(tries 40); do
  held_up_mid="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$held_up_mid" ] && [ "$held_up_mid" != "$held_boundary" ] && break
  sleep 0.01
done
wait "$held_pid"
printf 'gg' >&9
for _ in $(tries 40); do
  held_reset="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ "$held_reset" = "$edge_first" ] && break
  sleep 0.02
done
sleep 0.25
held_reset_stable="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
if [ "$held_mid" != "$held_start" ] &&
  [ "$held_boundary" = "$held_stable" ] &&
  [ "$held_up_mid" != "$held_boundary" ] &&
  [ "$held_reset" = "$edge_first" ] &&
  [ "$held_reset_stable" = "$edge_first" ]; then
  sustained_navigation_works=1
fi

wheel_burst_works=0
wheel_burst_selected="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
wheel_burst_top="$(top_row)"
wheel_steps() {
  grep -c '# key .*WheelDown' "$tmp/daemon-trace.log" || true
}
wheel_burst_before="$(wheel_steps)"
(
  for _ in $(seq 1 40); do
    printf '\033[<65;5;5M' >&9
    sleep 0.005
  done
) &
wheel_pid=$!
wheel_burst_mid="$wheel_burst_top"
for _ in $(tries 40); do
  wheel_burst_mid="$(top_row)"
  [ "$wheel_burst_mid" != "$wheel_burst_top" ] && break
  sleep 0.01
done
wait "$wheel_pid"
# Wheel steps reach the daemon as control-mode buffer notifications, gg through
# the key FIFO, so gg can overtake the tail of the burst. Let every step land.
for _ in $(tries 100); do
  [ "$(wheel_steps)" -ge $((wheel_burst_before + 40)) ] && break
  sleep 0.02
done
printf 'gg' >&9
for _ in $(tries 40); do
  wheel_burst_reset="$(top_row)"
  [ "$wheel_burst_reset" = "$wheel_burst_top" ] && break
  sleep 0.02
done
sleep 0.25
wheel_burst_stable="$(top_row)"
wheel_burst_selected_after="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
if [ "$wheel_burst_mid" != "$wheel_burst_top" ] &&
  [ "$wheel_burst_reset" = "$wheel_burst_top" ] &&
  [ "$wheel_burst_stable" = "$wheel_burst_top" ] &&
  [ "$wheel_burst_selected_after" = "$wheel_burst_selected" ]; then
  wheel_burst_works=1
fi
for _ in $(tries 20); do
  wheel_up="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ -n "$wheel_up" ] && break
  sleep 0.05
done
wheel_selected="$wheel_up"
wheel_top_before="$(viewport_line)"
tmux -S "$sock" set-option -g @agenmux-wheel-jump 0.05
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" wheel "$sidebar" down
wheel_top_after="$wheel_top_before"
for _ in $(tries 20); do
  wheel_top_after="$(viewport_line)"
  [ "$wheel_top_after" != "$wheel_top_before" ] && break
  sleep 0.05
done
sleep 0.15
wheel_down="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
  sed -n '/❯/p' | head -n 1)"
wheel_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" \
  "$BIN" wheel "$sidebar" up
for _ in $(tries 20); do
  wheel_top_restored="$(viewport_line)"
  wheel_up="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ "$wheel_top_restored" = "$wheel_top_before" ] &&
    [ "$wheel_up" = "$wheel_selected" ] && break
  sleep 0.05
done
wheel_delay_works=0
if [ "$overflow_agents" -gt 32 ] &&
  [ "$wheel_top_after" != "$wheel_top_before" ] &&
  [ "$wheel_down" = "$wheel_selected" ] && [ "$wheel_focus" = "$sidebar" ] &&
  [ "$wheel_top_restored" = "$wheel_top_before" ] &&
  [ "$wheel_up" = "$wheel_selected" ]; then
  wheel_delay_works=1
fi
printf 'j' >&9
for _ in $(tries 20); do
  slow_gg_before="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$slow_gg_before" ] && [ "$slow_gg_before" != "$edge_first" ] && break
  sleep 0.05
done
printf 'g' >&9
sleep 1.2
printf 'g' >&9
sleep 0.2
slow_gg_after="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
slow_gg_expires=0
[ -n "$slow_gg_before" ] && [ "$slow_gg_after" = "$slow_gg_before" ] && slow_gg_expires=1
tmux -S "$sock" set-option -gu @agenmux-wheel-jump
tmux -S "$sock" list-windows -t navigation -F '#{window_id}	#{window_name}' |
  awk -F '\t' '$2 ~ /^overflow-/ { print $1 }' |
  while IFS= read -r window; do tmux -S "$sock" kill-window -t "$window"; done
for _ in $(tries 80); do
  remaining_agents="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { print length(seen) }' \
    "$tmp/agenmux-rows")"
  [ "$remaining_agents" -eq 2 ] && break
  sleep 0.1
done

# Simulate leaving through an agent jump, then restoring the exact client's
# sidebar-reader focus and navigation table.
tmux -S "$sock" switch-client -c "$client" -T root
tmux -S "$sock" switch-client -c "$client" -t "$work"
tmux -S "$sock" switch-client -c "$client" -t "$sidebar"
tmux -S "$sock" switch-client -c "$client" -T agenmux
return_table="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{client_key_table}')"
return_focus="$(tmux -S "$sock" display-message -p -c "$client" \
  '#{pane_title}')"
printf 'j' >&9
fourth="$third"
for _ in $(tries 20); do
  fourth="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ -n "$fourth" ] && [ "$fourth" != "$third" ] && break
  sleep 0.1
done

# Live search has its own key table: normal-mode action keys become query text
# and results update per key. Enter accepts query and restores j/k navigation;
# Escape then clears query/filter and restores the complete list.
printf '/navigation' >&9
search_works=0
search_targets=0
search_table=''
search_frame=''
for _ in $(tries 60); do
  search_targets="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { for (p in seen) n++; print n+0 }' \
    "$tmp/agenmux-rows")"
  search_frame="$(pane_header "$sidebar")"
  search_hint="$(bottom_hint "$sidebar")"
  search_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  if [ "$search_targets" -eq 2 ] &&
    has "$search_frame" '/navigation' &&
    has "$search_hint" 'esc clear' &&
    [ "$search_table" = agenmux-search ]; then
    search_works=1
    break
  fi
  sleep 0.05
done
# Paste through the attached tmux client, not paste-buffer -p (which bypasses
# tmux's client-side bracketed-paste decoding).
client_paste_works=0
printf '\025' >&9
for _ in $(tries 40); do
  client_paste_clear="$(pane_header "$sidebar")"
  ! has "$client_paste_clear" '/navigation' && break
  sleep 0.05
done
printf '\033[200~navigation\033[201~' >&9
for _ in $(tries 60); do
  client_paste_frame="$(pane_header "$sidebar")"
  if has "$client_paste_frame" '/navigation' &&
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux-search ]; then
    client_paste_works=1
    break
  fi
  sleep 0.05
done
printf '\r' >&9
search_accept_works=0
for _ in $(tries 20); do
  accept_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  accept_frame="$(pane_header "$sidebar")"
  accept_hint="$(bottom_hint "$sidebar")"
  if [ "$accept_table" = agenmux ] &&
    has "$accept_frame" '/navigation' &&
    has "$accept_hint" 'j/K'; then
    search_accept_works=1
    break
  fi
  sleep 0.05
done
accepted_cursor="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
  sed -n '/❯/p' | head -n 1)"
printf 'G' >&9
search_edges_work=0
for _ in $(tries 20); do
  search_last="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  [ -n "$search_last" ] && [ "$search_last" != "$accepted_cursor" ] && break
  sleep 0.05
done
printf 'gg' >&9
for _ in $(tries 20); do
  search_first="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  if [ -n "$accepted_cursor" ] && [ "$search_first" = "$accepted_cursor" ]; then
    search_edges_work=1
    break
  fi
  sleep 0.05
done
printf 'j' >&9
search_jk_works=0
for _ in $(tries 20); do
  filtered_cursor="$(tmux -S "$sock" capture-pane -p -t "$sidebar" |
    sed -n '/❯/p' | head -n 1)"
  if [ -n "$filtered_cursor" ] && [ "$filtered_cursor" != "$accepted_cursor" ]; then
    search_jk_works=1
    break
  fi
  sleep 0.05
done
printf '\033' >&9
search_blur_works=0
for _ in $(tries 20); do
  blur_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  blur_targets="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { for (p in seen) n++; print n+0 }' \
    "$tmp/agenmux-rows")"
  blur_frame="$(pane_header "$sidebar")"
  if [ "$blur_table" = agenmux ] && [ "$blur_targets" -eq 2 ] &&
    ! has "$blur_frame" '/navigation'; then
    search_blur_works=1
    break
  fi
  sleep 0.05
done

# `f` replaces text search and toggles the User attention projection. It is
# synchronous so fast presses cannot reorder; j/k still navigate results.
printf 'f' >&9
attention_filter_works=0
for _ in $(tries 20); do
  attention_targets="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { for (p in seen) n++; print n+0 }' \
    "$tmp/agenmux-rows")"
  attention_frame="$(pane_header "$sidebar")"
  attention_hint="$(bottom_hint "$sidebar")"
  if [ "$attention_targets" -eq 0 ] &&
    has "$attention_frame" '[attention]' &&
    has "$attention_hint" 'f attention' &&
    has "$attention_hint" 'j/K'; then
    attention_filter_works=1
    break
  fi
  sleep 0.05
done
printf 'f' >&9
all_filter_works=0
for _ in $(tries 20); do
  all_targets="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { for (p in seen) n++; print n+0 }' \
    "$tmp/agenmux-rows")"
  all_frame="$(pane_header "$sidebar")"
  if [ "$all_targets" -eq 2 ] &&
    ! has_re "$all_frame" '/navigation:1|\[attention\]'; then
    all_filter_works=1
    break
  fi
  sleep 0.05
done

# `config reload` must reach the running daemon, not just the key tables: set a
# filter so the navigation hint is on screen, edit the file, and watch the hint
# rename itself without the sidebar being reopened.
printf 'f' >&9
reload_hint_follows=0
printf '[display]\nshow_all_panes = true\n[tmux_management]\nenabled = false\n[keys.normal]\nup = ["Z"]\n' >"$XDG_CONFIG_HOME/agenmux/config.toml"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" config reload >/dev/null 2>&1 || true
for _ in $(tries 40); do
  reload_hint="$(bottom_hint "$sidebar")"
  reload_key="$(tmux -S "$sock" list-keys -T agenmux |
    awk '$4 == "Z" { print $4; exit }')"
  if has "$reload_hint" 'j/Z' && [ "$reload_key" = Z ]; then
    reload_hint_follows=1
    break
  fi
  sleep 0.1
done
# Reinstalling the tables briefly drops the client to root; wait for the
# reclaim before sending more keys, or they land in the wrong table.
for _ in $(tries 40); do
  reload_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  [ "$reload_table" = agenmux ] && break
  sleep 0.05
done
printf '\033' >&9
# Let the filter clear and the client settle before proving that ordinary
# inventory rows use the same real keyboard and mouse navigation paths.
for _ in $(tries 40); do
  reload_cleared="$(pane_header "$sidebar")"
  reload_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  if ! has "$reload_cleared" '[' &&
    [ "$reload_table" = agenmux ]; then
    break
  fi
  sleep 0.05
done

ordinary_target="$(tmux -S "$sock" split-window -d -P -F '#{pane_id}' \
  -t navigation:1 'exec sleep 60')"
ordinary_keyboard_jump=0
ordinary_first_click=0
ordinary_mouse_jump=0
ordinary_restored_false=0
for _ in $(tries 60); do
  last_target="$(awk '$1 ~ /^%/ { pane=$1 } END { print pane }' \
    "$tmp/agenmux-rows")"
  [ "$last_target" = "$ordinary_target" ] && break
  sleep 0.05
done
printf 'G' >&9
for _ in $(tries 40); do
  selected_target="$(awk '$1 == target && $3 == 1 { print $1; exit }' \
    target="$ordinary_target" "$tmp/agenmux-rows")"
  [ "$selected_target" = "$ordinary_target" ] && break
  sleep 0.05
done
printf '\r' >&9
for _ in $(tries 40); do
  ordinary_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
  ordinary_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  if [ "$ordinary_focus" = "$ordinary_target" ] && [ "$ordinary_table" = root ]; then
    ordinary_keyboard_jump=1
    break
  fi
  sleep 0.05
done

# Move the cursor away before clicking so the first click can only select and
# only a double click can jump to the exact ordinary pane.
tmux -S "$sock" switch-client -c "$client" -t "$sidebar"
tmux -S "$sock" switch-client -c "$client" -T agenmux
printf 'gg' >&9
for _ in $(tries 40); do
  selected_target="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ -n "$selected_target" ] && [ "$selected_target" != "$ordinary_target" ] && break
  sleep 0.05
done
sidebar_left="$(tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_left}')"
sidebar_top="$(tmux -S "$sock" display-message -p -t "$sidebar" '#{pane_top}')"
mouse_x=$((sidebar_left + 1))
# The row map is rewritten on the daemon's schedule; a click aimed with a map
# that a scan then shifted lands one row off. Re-aim and retry a few times.
for _ in 1 2 3; do
  ordinary_row="$(awk -v target="$ordinary_target" '$1 == target { print NR; exit }' \
    "$tmp/agenmux-rows")"
  mouse_y=$((sidebar_top + ordinary_row))
  tmux -S "$sock" switch-client -c "$client" -t "$work"
  tmux -S "$sock" switch-client -c "$client" -T root
  printf '\033[<0;%d;%dM' "$mouse_x" "$mouse_y" >&9
  for _ in $(tries 40); do
    ordinary_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
    ordinary_table="$(tmux -S "$sock" display-message -p -c "$client" \
      '#{client_key_table}')"
    selected_target="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
    if [ "$ordinary_focus" = "$sidebar" ] && [ "$ordinary_table" = agenmux ] &&
      [ "$selected_target" = "$ordinary_target" ]; then
      ordinary_first_click=1
      break
    fi
    sleep 0.05
  done
  printf '\033[<0;%d;%dm' "$mouse_x" "$mouse_y" >&9
  [ "$ordinary_first_click" -eq 1 ] && break
  sleep 0.6
done
ordinary_held() {
  sleep 0.5
  ordinary_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
  ordinary_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  selected_target="$(awk '$3 == 1 { print $1; exit }' "$tmp/agenmux-rows")"
  [ "$ordinary_focus" = "$sidebar" ] && [ "$ordinary_table" = agenmux ] &&
    [ "$selected_target" = "$ordinary_target" ]
}
click_at() {
  printf '\033[<0;%d;%dM\033[<0;%d;%dm' "$mouse_x" "$1" "$mouse_x" "$1" >&9
}
# Past tmux's 300ms click timeout, a click on the selected record selects only.
ordinary_reclick_stays=0
ordinary_cross_stays=0
sleep 0.6
ordinary_row="$(awk -v target="$ordinary_target" '$1 == target { print NR; exit }' \
  "$tmp/agenmux-rows")"
mouse_y=$((sidebar_top + ordinary_row))
click_at "$mouse_y"
ordinary_held && ordinary_reclick_stays=1
# Within the timeout tmux reports a press on another record as SecondClick
# too; it selects that record without opening it.
other_row="$(awk -v target="$ordinary_target" \
  '$1 ~ /^%/ && $1 != target { print NR; exit }' "$tmp/agenmux-rows")"
sleep 0.6
click_at $((sidebar_top + other_row))
sleep 0.1
click_at "$mouse_y"
ordinary_held && ordinary_cross_stays=1
ordinary_cross="$ordinary_focus/$ordinary_table/$selected_target"
sleep 0.6
printf '\033[<0;%d;%dM\033[<0;%d;%dm' "$mouse_x" "$mouse_y" "$mouse_x" "$mouse_y" >&9
sleep 0.1
printf '\033[<0;%d;%dM' "$mouse_x" "$mouse_y" >&9
for _ in $(tries 40); do
  ordinary_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
  ordinary_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  if [ "$ordinary_focus" = "$ordinary_target" ] && [ "$ordinary_table" = root ]; then
    ordinary_mouse_jump=1
    break
  fi
  sleep 0.05
done
printf '\033[<0;%d;%dm' "$mouse_x" "$mouse_y" >&9

tmux -S "$sock" kill-pane -t "$ordinary_target"
tmux -S "$sock" switch-client -c "$client" -t "$sidebar"
tmux -S "$sock" switch-client -c "$client" -T agenmux
printf '[display]\nshow_all_panes = false\n[tmux_management]\nenabled = false\n[keys.normal]\nup = ["Z"]\n' \
  >"$XDG_CONFIG_HOME/agenmux/config.toml"
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" config reload >/dev/null
for _ in $(tries 60); do
  restored_targets="$(awk '$1 ~ /^%/ { seen[$1]=1 } END { print length(seen) }' \
    "$tmp/agenmux-rows")"
  restored_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  restored_focus="$(tmux -S "$sock" display-message -p -c "$client" '#{pane_id}')"
  if [ "$restored_targets" -eq 2 ] &&
    ! grep -Fq "$ordinary_target" "$tmp/agenmux-rows" &&
    [ "$restored_table" = agenmux ] && [ "$restored_focus" = "$sidebar" ]; then
    ordinary_restored_false=1
    break
  fi
  sleep 0.05
done
sleep 0.1

printf 'q' >&9
exit_table=agenmux
q_left=0
# teardown (kill pane + restore layout) is the slowest step: allow 5s
for _ in $(tries 100); do
  exit_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  exit_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  sidebar_count="$(tmux -S "$sock" list-panes -a -F '#{pane_title}' \
    2>/dev/null | awk '$0 == "agenmux" { n++ } END { print n+0 }')"
  if [ "$exit_table" = root ] && [ "$exit_focus" != agenmux ] &&
    [ "$sidebar_count" -eq 0 ]; then
    q_left=1
    break
  fi
  sleep 0.05
done

# Escape clears filters without closing. Reopen, enable User attention,
# reset it with a literal escape byte, then close explicitly with q.
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" toggle split "$client"
escape_ready=0
escape_sidebar=''
for _ in $(tries 40); do
  escape_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  escape_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  if [ "$escape_table" = agenmux ] && [ "$escape_focus" = agenmux ]; then
    escape_sidebar="$(tmux -S "$sock" list-panes -a \
      -f '#{==:#{pane_title},agenmux}' -F '#{pane_id}' | head -n 1)"
    [ -n "$escape_sidebar" ] || {
      sleep 0.05
      continue
    }
    escape_ready=1
    break
  fi
  sleep 0.05
done
# Settings uses the public split-mode key transport, persists through the existing
# config file, and stays usable when narrowed.
settings_open=0
settings_saved=0
settings_search=0
settings_backspace=0
settings_search_applied=0
settings_search_navigation=0
settings_dropdown=0
settings_cancelled=0
settings_responsive=0
settings_returned=0
printf 's' >&9
for _ in $(tries 30); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  settings_table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
  if has "$settings_frame" 'Display' && has "$settings_frame" 'mode:'; then
    settings_open=1
    break
  fi
  sleep 0.05
done
printf '/width' >&9
for _ in $(tries 30); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  if has "$settings_frame" '/ width_' && has "$settings_frame" 'sidebar_width' && has "$settings_frame" 'popup_width' && ! has "$settings_frame" 'mode:'; then
    settings_search=1
    break
  fi
  sleep 0.05
done
printf '\177' >&9
for _ in $(tries 20); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  if has "$settings_frame" '/ widt_'; then
    settings_backspace=1
    break
  fi
  sleep 0.05
done
printf 'h\r' >&9
for _ in $(tries 30); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  settings_table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
  if has "$settings_frame" '/ width' && ! has "$settings_frame" '/ width_' && [ "$settings_table" = agenmux ]; then
    settings_search_applied=1
    break
  fi
  sleep 0.05
done
printf 'j' >&9
for _ in $(tries 30); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  if has "$settings_frame" '❯ popup_width'; then
    settings_search_navigation=1
    break
  fi
  sleep 0.05
done
printf '\033' >&9
for _ in $(tries 20); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  if has "$settings_frame" '/ search' && [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ]; then
    break
  fi
  sleep 0.05
done
printf '\r' >&9
for _ in $(tries 20); do
  settings_table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
  [ "$settings_table" = agenmux-settings-edit ] && break
  sleep 0.05
done
settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
has "$settings_frame" '❯ split' && has "$settings_frame" '  popup' && settings_dropdown=1
# "j" moves the dropdown via the keymap; ESC alone still cancels. Arrow
# sequences (ESC [ B) race the escape-time on macOS and are covered elsewhere.
printf 'j' >&9
for _ in $(tries 20); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  has "$settings_frame" '  split' && has "$settings_frame" '❯ popup' && break
  sleep 0.02
done
printf '\033' >&9
for _ in $(tries 20); do
  if ! grep -q '^mode = ' "$XDG_CONFIG_HOME/agenmux/config.toml" &&
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ]; then
    settings_cancelled=1
    break
  fi
  sleep 0.05
done
printf '\r' >&9
for _ in $(tries 20); do
  [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux-settings-edit ] && break
  sleep 0.05
done
printf 'j\r' >&9
# Saving reinstalls the key tables through config reload; slow runners have
# taken several seconds for that.
for _ in $(tries 200); do
  if grep -q '^mode = "popup"' "$XDG_CONFIG_HOME/agenmux/config.toml" &&
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ]; then
    settings_saved=1
    break
  fi
  sleep 0.05
done
tmux -S "$sock" resize-pane -t "$escape_sidebar" -x 22
for _ in $(tries 20); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  settings_width="$(tmux -S "$sock" display-message -p -t "$escape_sidebar" '#{pane_width}')"
  if has "$settings_frame" 'display.mode' && [ "$settings_width" -eq 22 ]; then
    settings_responsive=1
    break
  fi
  sleep 0.05
done
printf '\r' >&9
for _ in $(tries 20); do
  [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux-settings-edit ] && break
  sleep 0.05
done
printf 'K\r' >&9
for _ in $(tries 200); do
  if grep -q '^mode = "split"' "$XDG_CONFIG_HOME/agenmux/config.toml" &&
    [ "$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')" = agenmux ]; then
    break
  fi
  sleep 0.05
done
printf '\033' >&9
for _ in $(tries 20); do
  settings_frame="$(tmux -S "$sock" capture-pane -p -t "$escape_sidebar")"
  settings_table="$(tmux -S "$sock" display-message -p -c "$client" '#{client_key_table}')"
  if [ "$settings_table" = agenmux ] && has "$settings_frame" 'codex'; then
    settings_returned=1
    break
  fi
  sleep 0.05
done

printf 'f' >&9
for _ in $(tries 20); do
  escape_frame="$(pane_header "$escape_sidebar")"
  has "$escape_frame" '[attention]' && break
  sleep 0.05
done
printf '\033' >&9
escape_reset=0
for _ in $(tries 20); do
  escape_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  escape_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  escape_frame="$(pane_header "$escape_sidebar")"
  if [ "$escape_table" = agenmux ] && [ "$escape_focus" = agenmux ] &&
    ! has "$escape_frame" '[attention]'; then
    escape_reset=1
    break
  fi
  sleep 0.05
done
printf 'q' >&9
escape_left=0
for _ in $(tries 20); do
  escape_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  escape_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  sidebar_count="$(tmux -S "$sock" list-panes -a -F '#{pane_title}' \
    2>/dev/null | awk '$0 == "agenmux" { n++ } END { print n+0 }')"
  if [ "$escape_table" = root ] && [ "$escape_focus" != agenmux ] &&
    [ "$sidebar_count" -eq 0 ]; then
    escape_left=1
    break
  fi
  sleep 0.05
done

# Uppercase Q closes too (alias of q).
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" toggle split "$client"
close_ready=0
for _ in $(tries 40); do
  close_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  close_focus="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{pane_title}')"
  if [ "$close_table" = agenmux ] && [ "$close_focus" = agenmux ]; then
    close_ready=1
    break
  fi
  sleep 0.05
done
printf 'Q' >&9
q_closed=0
for _ in $(tries 20); do
  close_table="$(tmux -S "$sock" display-message -p -c "$client" \
    '#{client_key_table}')"
  sidebar_count="$(tmux -S "$sock" list-panes -a -F '#{pane_title}' \
    2>/dev/null | awk '$0 == "agenmux" { n++ } END { print n+0 }')"
  if [ "$close_table" = root ] && [ "$sidebar_count" -eq 0 ]; then
    q_closed=1
    break
  fi
  sleep 0.05
done

# Popup mode shares the same Settings editor and persistence path.
settings_popup=0
env TMPDIR="$tmp" TMUX="$sock,$server_pid,0" AGENMUX_DIR="$DIR" \
  "$BIN" toggle popup "$client" &
popup_pid=$!
for _ in $(tries 40); do
  [ "$(tmux -S "$sock" display-message -p -c "$client" '#{popup_active}')" = 1 ] && break
  sleep 0.05
done
# Edit a text field: the display.mode dropdown opens on the popup's live
# effective value, so a relative move there is not deterministic. Rows are
# mode, show_all_panes, show_frame, sidebar_width; three j presses reach the width.
printf 's' >&9
printf 'jjj\r\177\17733\r' >&9
# A popup save reinstalls the key tables through config reload; a slow runner
# has taken over five seconds for that, so wait well past it.
for _ in $(tries 200); do
  if grep -q '^sidebar_width = 33' "$XDG_CONFIG_HOME/agenmux/config.toml"; then
    settings_popup=1
    break
  fi
  sleep 0.05
done
printf '\r\177\17730\r' >&9
for _ in $(tries 200); do
  grep -q '^sidebar_width = 30' "$XDG_CONFIG_HOME/agenmux/config.toml" && break
  sleep 0.05
done
printf '\033q' >&9
for _ in $(tries 30); do
  kill -0 "$popup_pid" 2>/dev/null || break
  sleep 0.05
done
kill "$popup_pid" 2>/dev/null || true
wait "$popup_pid" 2>/dev/null || true

# The notification click helper must target the exact pane through the most
# recently active real client, and a stale notification must be a no-op.
notification_client="$(tmux -S "$sock" list-clients \
  -f '#{?#{m:*control-mode*,#{client_flags}},0,1}' \
  -F '#{client_activity}\t#{client_name}' | sort -n | tail -n 1 | cut -f2-)"
notification_open_works=0
notification_stale_noop=0
if [ -n "$notification_client" ]; then
  "$BIN" notification-open "$sock" "$work" ''
  notification_focus="$(tmux -S "$sock" display-message -p \
    -c "$notification_client" '#{pane_id}')"
  [ "$notification_focus" = "$work" ] && notification_open_works=1

  "$BIN" notification-open "$sock" '%999999' ''
  notification_after_stale="$(tmux -S "$sock" display-message -p \
    -c "$notification_client" '#{pane_id}')"
  [ "$notification_after_stale" = "$notification_focus" ] &&
    notification_stale_noop=1
fi

if [ "$table" = agenmux ] && [ "$initial_focus" = agenmux ] &&
  [ "$inactive_hint_hidden" -eq 1 ] &&
  [ "$chooser_open_unzoomed" -eq 1 ] && [ "$chooser_width" = 30 ] &&
  [ "$ctrl_l_works" -eq 1 ] &&
  [ "$repeat_left_works" -eq 1 ] &&
  [ "$missing_client_noop" -eq 1 ] &&
  [ "$empty_click_works" -eq 1 ] &&
  [ "$stale_click_works" -eq 1 ] &&
  [ "$non_agent_locations_work" -eq 1 ] &&
  [ "$agent_missing_client_noop" -eq 1 ] &&
  [ "$vanished_sidebar_noop" -eq 1 ] &&
  [ "$valid_click_works" -eq 1 ] &&
  [ "$settings_hint_visible" -eq 1 ] &&
  [ "$picker_open" -eq 1 ] && [ "$picker_click_works" -eq 1 ] &&
  [ "$picker_reclaimed" -eq 1 ] &&
  [ "$table_after_j" = agenmux ] &&
  has "$control_flags" control-mode &&
  [ "$second" != "$picker_return" ] && [ "$third" = "$picker_return" ] &&
  [ "$wheel_down" = "$wheel_selected" ] &&
  [ "$wheel_up" = "$wheel_selected" ] &&
  [ "$wheel_delay_works" -eq 1 ] &&
  [ "$wheel_burst_works" -eq 1 ] &&
  [ "$sustained_navigation_works" -eq 1 ] &&
  [ "$scrollbar_works" -eq 1 ] &&
  [ "$edge_long_list_works" -eq 1 ] &&
  [ "$slow_gg_expires" -eq 1 ] &&
  [ "$return_table" = agenmux ] && [ "$return_focus" = agenmux ] &&
  [ "$fourth" != "$third" ] && [ "$search_works" -eq 1 ] &&
  [ "$client_paste_works" -eq 1 ] &&
  [ "$search_accept_works" -eq 1 ] && [ "$search_jk_works" -eq 1 ] &&
  [ "$search_edges_work" -eq 1 ] &&
  [ "$search_blur_works" -eq 1 ] && [ "$attention_filter_works" -eq 1 ] &&
  [ "$all_filter_works" -eq 1 ] && [ "$reload_hint_follows" -eq 1 ] &&
  [ "$ordinary_keyboard_jump" -eq 1 ] && [ "$ordinary_first_click" -eq 1 ] &&
  [ "$ordinary_reclick_stays" -eq 1 ] && [ "$ordinary_cross_stays" -eq 1 ] &&
  [ "$ordinary_mouse_jump" -eq 1 ] && [ "$ordinary_restored_false" -eq 1 ] &&
  [ "$exit_table" = root ] && [ "$q_left" -eq 1 ] &&
  [ "$settings_open" -eq 1 ] && [ "$settings_search" -eq 1 ] && [ "$settings_backspace" -eq 1 ] &&
  [ "$settings_search_applied" -eq 1 ] && [ "$settings_search_navigation" -eq 1 ] && [ "$settings_dropdown" -eq 1 ] &&
  [ "$settings_cancelled" -eq 1 ] &&
  [ "$settings_saved" -eq 1 ] &&
  [ "$settings_responsive" -eq 1 ] && [ "$settings_returned" -eq 1 ] &&
  [ "$escape_ready" -eq 1 ] && [ "$escape_reset" -eq 1 ] &&
  [ "$escape_left" -eq 1 ] && [ "$close_ready" -eq 1 ] &&
  [ "$q_closed" -eq 1 ] &&
  [ "$settings_popup" -eq 1 ] &&
  [ "$notification_open_works" -eq 1 ] &&
  [ "$notification_stale_noop" -eq 1 ]; then
  echo "ok   attached-client-jk-navigation"
else
  echo "client-paste: works=$client_paste_works clear=[$client_paste_clear] result=[$client_paste_frame]"
  echo "edge-nav: long=$edge_long_list_works slow=$slow_gg_expires search=$search_edges_work"
  echo "sustained-input: keys=$sustained_navigation_works [$held_start->$held_mid->$held_boundary/$held_stable->$held_up_mid->$held_reset/$held_reset_stable] wheel=$wheel_burst_works [$wheel_burst_top->$wheel_burst_mid->$wheel_burst_reset/$wheel_burst_stable selected=$wheel_burst_selected/$wheel_burst_selected_after]"
  echo "FAIL navigation-key-table: table=$table initial-focus=[$initial_focus] initial-hint=[$inactive_hint_hidden/$settings_hint_visible/$initial_hint] chooser=[$chooser_open_unzoomed/$chooser_state/$chooser_width] ctrl-l=[$ctrl_l_works/$ctrl_l_table/$ctrl_l_focus] repeat-left=$repeat_left_works missing-client=[$missing_client_noop/$missing_client_table/$missing_secondary_table/$missing_client_focus] empty-click=[$empty_click_works/$empty_click_table/$secondary_click_table/$empty_click_focus/green=$empty_click_green] stale-click=[$stale_click_works/$stale_click_table/$stale_click_focus] non-agent=[$non_agent_locations_work/$location_table/$location_focus] agent-missing-client=[$agent_missing_client_noop/$agent_missing_primary_table/$agent_missing_secondary_table/$agent_missing_focus] vanished-sidebar=[$vanished_sidebar_noop/$vanished_sidebar_table/$vanished_sidebar_focus] valid-click=[$valid_click_works/reclick=$reclick_stays/$valid_click_table/$valid_click_focus/$valid_target] picker=[$picker_open/click=$picker_click_works/$picker_click_table/$picker_click_focus/rows=$picker_click_rows/frame=$picker_click_first/$picker_reclaimed/$picker_table/$picker_before/$picker_return] after-j=$table_after_j control=[$control/$control_flags] first=[$first] second=[$second] third=[$third] wheel=[$wheel_down/$wheel_up/scroll=$wheel_delay_works/top=$wheel_top_before->$wheel_top_after->$wheel_top_restored/focus=$wheel_focus] return=[$return_table/$return_focus] fourth=[$fourth] search=[$search_works/$search_targets/$search_table/$search_frame/$search_hint/accept=$search_accept_works/$accept_table/$accept_frame/$accept_hint/jk=$search_jk_works/$accepted_cursor/$filtered_cursor/blur=$search_blur_works/$blur_table/$blur_targets] filters=[$attention_filter_works/$attention_targets/$attention_frame/$attention_hint/$all_filter_works/$all_targets/$all_frame] reload=[$reload_hint_follows/$reload_hint] ordinary=[$ordinary_keyboard_jump/$ordinary_first_click/reclick=$ordinary_reclick_stays/cross=$ordinary_cross_stays:$ordinary_cross/$ordinary_mouse_jump/$ordinary_restored_false target=$ordinary_target focus=$ordinary_focus table=$ordinary_table] q-leave=[$q_left/$exit_table/$exit_focus] escape=[$escape_ready/$escape_reset/$escape_left/$escape_table/$escape_focus/$escape_frame] Q-close=[$close_ready/$q_closed/$close_table] notification-open=[$notification_open_works/$notification_stale_noop/$notification_client]"
  echo "settings: open=$settings_open search=$settings_search backspace=$settings_backspace applied=$settings_search_applied navigation=$settings_search_navigation dropdown=$settings_dropdown cancelled=$settings_cancelled saved=$settings_saved responsive=$settings_responsive returned=$settings_returned popup=$settings_popup"
  diagnose
  exit 1
fi
