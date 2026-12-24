#!/usr/bin/env bash

# Install and execute the published binary, then build this checkout and run it
# through the plugin in an isolated tmux server.
set -euo pipefail

# grep -q exits at the first match, and pipefail turns the writer's EPIPE into a failure
has() { [[ $1 == *"$2"* ]]; }
has_re() { [[ $1 =~ $2 ]]; }
has_line() { [[ $'\n'"$1"$'\n' == *$'\n'"$2"$'\n'* ]]; }

DIR="$(cd "$(dirname "$0")/../.." && pwd)"
. "$DIR/tests/sh/helpers/poll.sh"

root="$(mktemp -d "${TMPDIR:-/tmp}/agenmux-sanity.XXXXXX")"
plugin="$root/plugin"
active_socket=""
started=$SECONDS

cleanup() {
  [ -z "$active_socket" ] || tmux -L "$active_socket" kill-server 2>/dev/null || true
  rm -rf "$root"
}
trap cleanup EXIT

mkdir -p "$plugin" "$root/home" "$root/tmp" "$root/bin"
cp -R "$DIR/agents" "$DIR/scripts" "$DIR/src" "$plugin/"
cp "$DIR/agenmux.tmux" "$DIR/Cargo.toml" "$DIR/Cargo.lock" "$plugin/"
export HOME="$root/home"
export XDG_CONFIG_HOME="$root/home/.config"
export TMPDIR="$root/tmp"
export TERM=xterm-256color
case "$(tmux -V)" in
'tmux 3.7'*) ;;
*)
  printf 'FAIL: tmux 3.7 required, found %s\n' "$(tmux -V)" >&2
  exit 1
  ;;
esac

# A real executable name identifies Codex; the pane title supplies its state.
rustc "$DIR/tests/helpers/fake-agent.rs" -o "$root/bin/codex"

run_tmux_case() {
  local name="$1" bin="$2" socket
  local socket_path server_pid tmux_env rows status sidebar frame i viewer_pid client runtime
  runtime="$root/runtime-$name"
  mkdir -p "$runtime"
  socket="agenmux-sanity-$name-$$"
  active_socket="$socket"

  tmux -L "$socket" -f /dev/null new-session -d -s sanity -x 100 -y 30 \
    -c "$plugin" "$root/bin/codex"
  expect -c "log_user 0; set timeout -1; spawn tmux -L $socket attach-session -t sanity; expect eof" \
    >"$root/$name-client.log" 2>&1 &
  viewer_pid=$!
  for _ in $(tries 30); do
    [ -n "$(tmux -L "$socket" list-clients -F '#{client_name}' 2>/dev/null)" ] && break
    sleep 0.1
  done
  client="$(tmux -L "$socket" list-clients -F '#{client_name}' | head -n 1)"
  [ -n "$client" ]
  tmux -L "$socket" set-option -p allow-rename off
  tmux -L "$socket" select-pane -T 'Action Required'
  tmux -L "$socket" set-option -g @agenmux-bin "$bin"
  tmux -L "$socket" set-option -g status-right '#{agenmux}'
  tmux -L "$socket" run-shell "bash '$plugin/agenmux.tmux'"

  tmux -L "$socket" list-keys -T prefix |
    grep -Fq '/agenmux.tmux' &&
    has "$(tmux -L "$socket" list-keys -T prefix)" ' activate '
  socket_path="$(tmux -L "$socket" display-message -p '#{socket_path}')"
  server_pid="$(tmux -L "$socket" display-message -p '#{pid}')"
  tmux_env="$socket_path,$server_pid,0"

  rows=""
  i=0
  while [ "$i" -lt 50 ]; do
    rows="$(TMPDIR="$runtime" TMUX="$tmux_env" "$bin" list)"
    case "$rows" in *$'\tcodex\tblocked\t'*) break ;; esac
    sleep 0.1
    i=$((i + 1))
  done
  case "$rows" in
  *$'\tcodex\tblocked\t'*) ;;
  *)
    printf 'FAIL %s: Codex blocked row not found\n%s\n' "$name" "$rows" >&2
    tmux -L "$socket" list-panes -a -F '#{pane_id} #{pane_pid} #{pane_current_command} #{pane_title}' >&2
    return 1
    ;;
  esac

  status="$(TMPDIR="$runtime" TMUX="$tmux_env" "$bin" status)"
  [ "$status" = '#[fg=red]⣿#[default]1' ] || {
    printf 'FAIL %s: unexpected status: %s\n' "$name" "$status" >&2
    return 1
  }

  TMPDIR="$runtime" TMUX="$tmux_env" AGENMUX_DIR="$plugin" "$bin" toggle split "$client"
  frame=""
  i=0
  while [ "$i" -lt 50 ]; do
    # mirror mode marks panes by title (no @agenmux-sidebar option)
    sidebar="$(tmux -L "$socket" list-panes -a -F '#{pane_id}|#{pane_title}' |
      awk -F'|' '$2 == "agenmux" { print $1; exit }')"
    if [ -n "$sidebar" ]; then
      frame="$(tmux -L "$socket" capture-pane -p -t "$sidebar" 2>/dev/null || true)"
      has "$frame" codex && break
    fi
    sleep 0.1
    i=$((i + 1))
  done
  has "$frame" codex || {
    printf 'FAIL %s: sidebar did not render Codex\n%s\n' "$name" "$frame" >&2
    tmux -L "$socket" list-clients -F '#{client_name} #{client_flags} #{pane_id} #{window_id}' >&2 || true
    tmux -L "$socket" list-panes -a -F '#{pane_id} #{window_id} #{pane_width} #{pane_height} #{pane_title} #{pane_current_command}' >&2 || true
    tmux -L "$socket" show-options -g | grep '^@agenmux-' >&2 || true
    find "$runtime" -maxdepth 1 -type f -exec ls -l {} \; >&2 || true
    return 1
  }

  tmux -L "$socket" kill-server
  wait "$viewer_pid" 2>/dev/null || true
  active_socket=""
  printf 'ok   %s binary in real tmux\n' "$name"
}

run_immediate_popup_bootstrap() { # verified|cargo|bad-checksum
  local mode="$1" case_root="$root/popup-$1" case_plugin="$root/popup-$1/plugin"
  local case_bin="$root/popup-$1/bin" downloads="$root/popup-$1/downloads"
  local marker="$root/popup-$1/opened" socket="agenmux-popup-$1-$$"
  local package tag archive expect_pid opened=0 i
  mkdir -p "$case_plugin" "$case_bin" "$downloads"
  cp -R "$DIR/agents" "$DIR/scripts" "$case_plugin/"
  cp "$DIR/agenmux.tmux" "$DIR/Cargo.toml" "$case_plugin/"
  tag="$(bash "$DIR/scripts/version.sh" tag)"
  case "$(uname -s):$(uname -m)" in
  Darwin:arm64) package=agenmux-macos-aarch64 ;;
  Darwin:x86_64) package=agenmux-macos-x86_64 ;;
  Linux:aarch64 | Linux:arm64) package=agenmux-linux-aarch64 ;;
  Linux:x86_64 | Linux:amd64) package=agenmux-linux-x86_64 ;;
  *)
    printf 'FAIL popup bootstrap: unsupported platform\n' >&2
    return 1
    ;;
  esac

  if [ "$mode" = cargo ]; then
    cat >"$case_plugin/Cargo.toml" <<TOML
[package]
name = "agenmux"
version = "${tag#v}"
edition = "2021"
TOML
    mkdir -p "$case_plugin/src"
    cat >"$case_plugin/src/main.rs" <<RS
fn main() {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.get(0).map(String::as_str) == Some("--version") {
        println!("agenmux ${tag#v}");
    } else if args.get(0).map(String::as_str) == Some("toggle")
        && args.get(1).map(String::as_str) == Some("popup")
    {
        std::fs::write("$marker", "opened").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}
RS
    printf '#!/usr/bin/env bash\nexit 1\n' >"$case_bin/curl"
    printf '#!/usr/bin/env bash\nexit 1\n' >"$case_bin/git"
  else
    mkdir -p "$downloads/$tag/$package/target/release"
    cat >"$downloads/$tag/$package/target/release/agenmux" <<SH
#!/usr/bin/env bash
if [ "\${1:-}" = --version ]; then
  printf 'agenmux ${tag#v}\n'
elif [ "\${1:-}" = toggle ] && [ "\${2:-}" = popup ]; then
  printf opened >"$marker"
  sleep 0.3
fi
SH
    chmod +x "$downloads/$tag/$package/target/release/agenmux"
    archive="$downloads/$tag/$package.tar.gz"
    tar -czf "$archive" -C "$downloads/$tag" "$package"
    rm -rf "$downloads/$tag/$package"
    if [ "$mode" = bad-checksum ]; then
      printf '%064d  ./%s.tar.gz\n' 0 "$package" >"$downloads/$tag/SHA256SUMS"
      printf '#!/usr/bin/env bash\nexit 1\n' >"$case_bin/cargo"
    elif command -v sha256sum >/dev/null; then
      (cd "$downloads/$tag" && sha256sum "./$package.tar.gz" >SHA256SUMS)
    else
      (cd "$downloads/$tag" && shasum -a 256 "./$package.tar.gz" >SHA256SUMS)
    fi
    cat >"$case_bin/curl" <<'SH'
#!/usr/bin/env bash
url=""; out=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) shift; out="$1" ;;
    http*) url="$1" ;;
  esac
  shift
done
case "$url" in
  */releases/latest) printf '%s/tag/%s' "$url" "$BOOTSTRAP_TAG" ;;
  *) cp "$BOOTSTRAP_DOWNLOADS/$BOOTSTRAP_TAG/${url##*/}" "$out" ;;
esac
SH
    printf '#!/usr/bin/env bash\nexit 1\n' >"$case_bin/git"
  fi
  chmod +x "$case_bin"/*

  PATH="$case_bin:$PATH" BOOTSTRAP_TAG="$tag" BOOTSTRAP_DOWNLOADS="$downloads" \
    tmux -L "$socket" -f /dev/null new-session -d -s popup -x 100 -y 30
  active_socket="$socket"
  tmux -L "$socket" set-environment -g PATH "$case_bin:$PATH"
  tmux -L "$socket" set-environment -g BOOTSTRAP_TAG "$tag"
  tmux -L "$socket" set-environment -g BOOTSTRAP_DOWNLOADS "$downloads"
  [ -z "${RUSTUP_HOME:-}" ] || tmux -L "$socket" set-environment -g RUSTUP_HOME "$RUSTUP_HOME"
  tmux -L "$socket" set-environment -g CARGO_HOME "$case_root/cargo-home"
  tmux -L "$socket" set-environment -g CARGO_TARGET_DIR "$case_plugin/target"
  tmux -L "$socket" set-option -g @agenmux-popup-key e
  tmux -L "$socket" run-shell "bash '$case_plugin/agenmux.tmux'"
  expect -c "log_user 0; set timeout -1; spawn tmux -L $socket attach-session -t popup; after 50; send \\002e; expect eof" &
  expect_pid=$!

  for i in $(tries 600); do
    if [ -e "$marker" ]; then
      opened=1
      break
    fi
    if [ "$mode" = bad-checksum ] && tmux -L "$socket" show-messages 2>/dev/null |
      grep -Fq 'agenmux: native engine installation failed'; then
      break
    fi
    sleep 0.1
  done
  kill "$expect_pid" 2>/dev/null || true
  wait "$expect_pid" 2>/dev/null || true

  if [ "$mode" = bad-checksum ]; then
    [ ! -e "$case_plugin/target/release/agenmux" ]
    [ ! -e "$marker" ]
    tmux -L "$socket" show-messages |
      grep -Fq 'agenmux: native engine installation failed'
  else
    [ "$opened" -eq 1 ]
    [ -x "$case_plugin/target/release/agenmux" ]
  fi
  tmux -L "$socket" kill-server 2>/dev/null || true
  active_socket=""
  printf 'ok   source then immediate popup (%s)\n' "$mode"
}

run_immediate_popup_bootstrap verified
run_immediate_popup_bootstrap cargo
run_immediate_popup_bootstrap bad-checksum

# Clean checkout: source the TPM entrypoint and activate immediately, before a
# native engine exists. Activation must wait for the eager installer and then
# open the requested split in the same action. Verified, Cargo, and bad-checksum
# popup bootstrap paths are covered above.
bootstrap_socket="agenmux-sanity-bootstrap-$$"
bootstrap_runtime="$root/runtime-bootstrap"
mkdir -p "$bootstrap_runtime"
active_socket="$bootstrap_socket"
# This checkout is ahead of the latest published binary, whose CLI may not yet
# include native toggle. Force the already-covered Cargo fallback so this case
# executes the current source without restoring a Bash runtime path.
mkdir -p "$root/bootstrap-bin"
printf '#!/usr/bin/env bash\nexit 1\n' >"$root/bootstrap-bin/curl"
printf '#!/usr/bin/env bash\nexit 1\n' >"$root/bootstrap-bin/git"
chmod +x "$root/bootstrap-bin/curl" "$root/bootstrap-bin/git"
PATH="$root/bootstrap-bin:$PATH" tmux -L "$bootstrap_socket" -f /dev/null \
  new-session -d -s bootstrap -x 100 -y 30 -c "$plugin" "$root/bin/codex"
expect -c "log_user 0; set timeout -1; spawn tmux -L $bootstrap_socket attach-session -t bootstrap; expect eof" \
  >"$root/bootstrap-client.log" 2>&1 &
bootstrap_viewer=$!
for _ in $(tries 30); do
  [ -n "$(tmux -L "$bootstrap_socket" list-clients -F '#{client_name}' 2>/dev/null)" ] && break
  sleep 0.1
done
bootstrap_client="$(tmux -L "$bootstrap_socket" list-clients -F '#{client_name}' | head -n 1)"
[ -n "$bootstrap_client" ]
tmux -L "$bootstrap_socket" set-environment -g PATH "$root/bootstrap-bin:$PATH"
tmux -L "$bootstrap_socket" set-option -g status-right '#{agenmux}'
tmux -L "$bootstrap_socket" run-shell "bash '$plugin/agenmux.tmux'"
bootstrap_path="$(tmux -L "$bootstrap_socket" display-message -p '#{socket_path}')"
bootstrap_pid="$(tmux -L "$bootstrap_socket" display-message -p '#{pid}')"
if ! env PATH="$root/bootstrap-bin:$PATH" TMPDIR="$bootstrap_runtime" AGENMUX_DEBUG="$root/bootstrap-debug" \
  TMUX="$bootstrap_path,$bootstrap_pid,0" bash "$plugin/agenmux.tmux" activate '' "$bootstrap_client"; then
  cat "$HOME/.local/state/agenmux/daemon.log" >&2 2>/dev/null || true
  cat "$root/bootstrap-debug" >&2 2>/dev/null || true
  tmux -L "$bootstrap_socket" list-clients -F '#{client_name} #{client_flags} #{pane_id}' >&2 || true
  tmux -L "$bootstrap_socket" list-panes -a -F '#{pane_id} #{pane_title} #{@agenmux}' >&2 || true
  exit 1
fi
for _ in $(tries 80); do
  has_line "$(tmux -L "$bootstrap_socket" list-panes -a -F '#{pane_title}')" agenmux && break
  sleep 0.1
done
[ -x "$plugin/target/release/agenmux" ]
has_line "$(tmux -L "$bootstrap_socket" list-panes -a -F '#{pane_title}')" agenmux
# The status segment runs the engine through tmux options rather than a baked
# path, so the installed value names the option, not the binary.
tmux -L "$bootstrap_socket" show-option -gqv status-right |
  grep -Fq '#{q:@agenmux-runtime-bin} status'
printf 'ok   clean checkout first activation installs and opens native split\n'
tmux -L "$bootstrap_socket" kill-server
wait "$bootstrap_viewer" 2>/dev/null || true
active_socket=""

# The one-line installer against a live server: it must write the conf line,
# create the config root, and its reload must run agenmux.tmux (the launcher
# binding is the proof). HOME sits under $root so nothing touches the runner's
# dotfiles.
install_socket="agenmux-sanity-install-$$"
active_socket="$install_socket"
. "$DIR/tests/sh/helpers/install-fixture.sh"
install_fixture "$DIR" "$root/src"
tmux -L "$install_socket" -f /dev/null new-session -d -s install -x 100 -y 30
install_path="$(tmux -L "$install_socket" display-message -p '#{socket_path}')"
install_pid="$(tmux -L "$install_socket" display-message -p '#{pid}')"
install_out="$(TMUX="$install_path,$install_pid,0" AGENMUX_REPO="$root/src" \
  sh "$DIR/install.sh" 2>&1)" || {
  printf 'FAIL installer: %s\n' "$install_out" >&2
  exit 1
}
has_line "$(cat "$HOME/.tmux.conf")" 'run-shell "~/.local/share/agenmux/agenmux.tmux"'
[ -d "$XDG_CONFIG_HOME/agenmux/agents" ]
has "$(tmux -L "$install_socket" list-keys -T prefix)" '/agenmux.tmux'
has "$install_out" 'reloaded'
# The reload no longer blocks on the engine install; wait for its lock so the
# checkout is not removed mid-build. The pause lets the background job take it.
sleep 1
tmux -L "$install_socket" wait-for -L agenmux-install
tmux -L "$install_socket" wait-for -U agenmux-install
tmux -L "$install_socket" kill-server
active_socket=""
rm -rf "$HOME/.tmux" "$HOME/.local/share/agenmux" "$HOME/.tmux.conf"
printf 'ok   one-line installer wrote conf, config root, and reloaded a live server\n'

# The same installer on a terminal: prompts read /dev/tty, so drive them with
# expect. First decline, so the conf stays empty and the second run asks again;
# then reject a key with a space, pick custom keys, accept. No server on this
# socket dir, so the reload branch is skipped.
wizard() { # answers...
  TMUX_TMPDIR="$root/no-server" AGENMUX_REPO="$root/src" expect -c "
    set timeout 30
    log_user 0
    spawn sh $DIR/install.sh
    $1
    expect eof
    lassign [wait] pid spawnid os_error exit_code
    exit \$exit_code
  "
}
mkdir -p "$root/no-server"
wizard '
    expect "show as an icon" { send "n\r" }
    expect "Integrations" { send "\r" }
    expect "Sidebar toggle" { send "\r" }
    expect "Popup toggle" { send "\r" }
    expect "Add them to" { send "n\r" }
'
[ ! -s "$HOME/.tmux.conf" ]
has_line "$(cat "$XDG_CONFIG_HOME/agenmux/config.toml")" 'agent_label = "text"'
wizard '
    expect "show as an icon" { send "\r" }
    expect "Integrations" { send "\r" }
    expect "Sidebar toggle" { send "C g\r" }
    expect "one key name" {}
    expect "Sidebar toggle" { send "C-g\r" }
    expect "Popup toggle" { send "F5\r" }
    expect "Add them to" { send "y\r" }
'
has_line "$(cat "$HOME/.tmux.conf")" "set -g @agenmux-key 'C-g'"
has_line "$(cat "$HOME/.tmux.conf")" "set -g @agenmux-popup-key 'F5'"
has_line "$(cat "$HOME/.tmux.conf")" 'run-shell "~/.local/share/agenmux/agenmux.tmux"'
[ "$(wc -l <"$HOME/.tmux.conf")" -eq 3 ]
# A re-run starts checked; unchecking tmux removes its lines.
wizard '
    expect "show as an icon" { send "\r" }
    expect "Integrations" { send " \r" }
    expect "Remove them" { send "y\r" }
'
[ ! -s "$HOME/.tmux.conf" ]
rm -rf "$HOME/.tmux" "$HOME/.local/share/agenmux" "$HOME/.tmux.conf" "$XDG_CONFIG_HOME/agenmux/config.toml"
printf 'ok   installer prompts: decline leaves conf empty, custom keys written once, uncheck removes\n'

phase=$SECONDS
bash "$plugin/scripts/install-bin.sh"
download_seconds=$((SECONDS - phase))
downloaded="$plugin/target/release/agenmux"
[ -x "$downloaded" ]
[ -s "$plugin/target/release/.agenmux-version" ]
# the sidebar's update notice and version picker read these
[ -s "$plugin/target/release/.agenmux-latest" ]
[ -s "$plugin/target/release/.agenmux-tags" ]
state="$("$downloaded" detect "$plugin/agents/codex.conf" "$DIR/tests/fixtures/codex/blocked.txt")"
[ "$state" = blocked ]
printf 'ok   downloaded binary verified and executed\n'
printf 'time download: %ss\n' "$download_seconds"

phase=$SECONDS
CARGO_HOME="$root/cargo" CARGO_TARGET_DIR="$root/build" \
  cargo build --release --locked --manifest-path "$DIR/Cargo.toml"
build_seconds=$((SECONDS - phase))
mkdir -p "$plugin/target/source"
cp "$root/build/release/agenmux" "$plugin/target/source/agenmux"

phase=$SECONDS
run_tmux_case source "$plugin/target/source/agenmux"
tmux_seconds=$((SECONDS - phase))
printf 'time source build: %ss\n' "$build_seconds"
printf 'time real tmux: %ss\n' "$tmux_seconds"
printf 'time total: %ss\n' "$((SECONDS - started))"
