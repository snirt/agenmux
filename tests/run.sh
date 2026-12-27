#!/usr/bin/env bash
# Shell/integration checks; Rust fixture detection is owned by tests/parity.rs.
DIR="$(cd "$(dirname "$0")/.." && pwd)"
. "$DIR/tests/sh/helpers/poll.sh"
fail=0
# Never let a developer's application file affect isolated harness fixtures.
config_home="$(mktemp -d)"
export XDG_CONFIG_HOME="$config_home"
export XDG_STATE_HOME="$config_home/state"
trap 'rm -rf "$config_home"' EXIT
# Stubbed checks must not resolve runtime files through the developer's server,
# and run against tmux even from inside a Rex block.
unset TMUX TMUX_PANE REX_SESSION REX_BLOCK REX_SERVER AGENMUX_RUNTIME_DIR
export AGENMUX_MUX=tmux

if [ -z "${AGENMUX_BIN:-}" ]; then
  BIN="$DIR/target/release/agenmux"
  PATH="$HOME/.cargo/bin:$PATH" cargo build --release --manifest-path "$DIR/Cargo.toml" || exit 1
else
  BIN="$AGENMUX_BIN"
  [ -x "$BIN" ] || {
    echo "FAIL configured AGENMUX_BIN is not executable"
    exit 1
  }
fi

if "$DIR/tests/sh/no-stale-runtime-refs.sh"; then
  echo "ok   no-stale-runtime-references"
else
  fail=1
fi
if "$DIR/tests/sh/no-stale-runtime-refs-self-test.sh"; then
  echo "ok   no-stale-runtime-reference-gate"
else
  fail=1
fi
if "$DIR/tests/sh/mux-boundary.sh"; then
  echo "ok   multiplexers-behind-the-seam"
else
  fail=1
fi
if "$DIR/tests/sh/mux-boundary-self-test.sh"; then
  echo "ok   multiplexer-seam-gate"
else
  fail=1
fi
lua="$(command -v lua || command -v lua5.4 || true)"
if [ -z "$lua" ]; then
  echo "FAIL rex-lua-layout-policy: lua is not installed"
  fail=1
elif (cd "$DIR" && "$lua" tests/rex/layout.lua); then
  echo "ok   rex-lua-layout-policy"
else
  fail=1
fi
if ! "$DIR/tests/sh/make-release.sh"; then
  fail=1
fi
if ! "$DIR/tests/sh/release-preparation.sh"; then
  fail=1
fi
if ! "$DIR/tests/sh/stale-dev-bin-recovery.sh"; then
  fail=1
fi
if ! "$DIR/tests/sh/install-script.sh"; then
  fail=1
fi
if ! "$DIR/tests/sh/pi-subject.sh"; then
  fail=1
fi

if [ "$fail" -eq 0 ]; then
  version="$(bash "$DIR/scripts/version.sh")"
  tag="$(bash "$DIR/scripts/version.sh" tag)"
  if [ "$tag" = "v$version" ] &&
    bash "$DIR/scripts/version.sh" check-tag "$tag" &&
    ! bash "$DIR/scripts/version.sh" check-tag "v0.0.0" 2>/dev/null; then
    echo "ok   version-derived-from-cargo-manifest"
  else
    echo "FAIL version-derived-from-cargo-manifest"
    fail=1
  fi
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  package="agenmux-macos-aarch64"
  mkdir -p "$tmp/plugin/scripts" "$tmp/plugin/site" "$tmp/downloads" "$tmp/bin"
  cp "$DIR/scripts/install-bin.sh" "$DIR/scripts/version.sh" \
    "$DIR/scripts/install-app.sh" "$tmp/plugin/scripts/"
  cp "$DIR/site/favicon.icns" "$tmp/plugin/site/"
  # a release whose engine prints its own tag, so which one got installed is
  # visible in the assertions below
  mk_release() {
    local t="$1" d="$tmp/downloads/$1"
    mkdir -p "$d/$package/target/release"
    printf '#!/usr/bin/env bash\ncase "$*" in\n--version) printf "agenmux %s\\n" ;;\n"internal notification-eligible") printf "%%s\\n" "${ELIGIBILITY_NOISE:-}" >&2; exit "${ELIGIBILITY_STATUS:-0}" ;;\n"") printf "%s\\n" ;;\n*) exit 2 ;;\nesac\n' "${t#v}" "$t" \
      >"$d/$package/target/release/agenmux"
    printf '#!/usr/bin/env bash\nexit 0\n' \
      >"$d/$package/target/release/agenmux-notifier"
    chmod +x "$d/$package/target/release/agenmux" \
      "$d/$package/target/release/agenmux-notifier"
    tar -czf "$d/$package.tar.gz" -C "$d" "$package"
    rm -rf "${d:?}/$package"
    if command -v sha256sum >/dev/null; then
      (cd "$d" && sha256sum "./$package.tar.gz" >SHA256SUMS)
    else
      (cd "$d" && shasum -a 256 "./$package.tar.gz" >SHA256SUMS)
    fi
  }
  set_version() {
    printf '[package]\nname = "agenmux"\nversion = "%s"\n' "$1" \
      >"$tmp/plugin/Cargo.toml"
    # a stale marker forces a check past the once-a-day throttle
    printf 'v0.0.0\nold-revision\n' >"$tmp/plugin/target/release/.agenmux-version"
  }
  install_bin() {
    # HOME sandbox: sync_app must never touch the real ~/Applications
    DOWNLOADS="$tmp/downloads" LATEST_TAG="$1" PATH="$tmp/bin:$PATH" \
      HOME="$tmp/home" bash "$tmp/plugin/scripts/install-bin.sh"
  }
  mk_release v0.1.0
  mk_release v0.1.1
  cat >"$tmp/bin/uname" <<'SH'
#!/usr/bin/env bash
[ "$1" = "-s" ] && printf 'Darwin\n' || printf 'arm64\n'
SH
  cat >"$tmp/bin/curl" <<'SH'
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
  */releases/latest) printf '%s/tag/%s' "$url" "$LATEST_TAG" ;;
  *)
    file="${url##*/}"; rest="${url%/*}"; tag="${rest##*/}"
    [ -f "$DOWNLOADS/$tag/$file" ] || exit 22   # no such release asset
    cp "$DOWNLOADS/$tag/$file" "$out"
    # a version switch landing while the archive downloads
    [ -z "${SWITCH_TO:-}" ] || case "$file" in *.tar.gz)
      printf '[package]\nname = "agenmux"\nversion = "%s"\n' "$SWITCH_TO" >"$SWITCH_MANIFEST" ;;
    esac
    ;;
esac
SH
  # rev-parse must fail (no repo); ls-remote feeds the version picker.
  # v0.1.2 is a tag with no release behind it (build still running, or failed):
  # it must never reach the recorded list, or the picker offers a version
  # whose binaries do not exist.
  cat >"$tmp/bin/git" <<'SH'
#!/usr/bin/env bash
case "$*" in
  *ls-remote*) printf 'ccc\trefs/tags/v0.1.2\naaa\trefs/tags/v0.1.1\nbbb\trefs/tags/v0.1.0\n' ;;
  *) exit 1 ;;
esac
SH
  printf '#!/usr/bin/env bash\nexit 0\n' >"$tmp/bin/codesign"
  chmod +x "$tmp/bin/uname" "$tmp/bin/curl" "$tmp/bin/git" "$tmp/bin/codesign"
  engine() { "$tmp/plugin/target/release/agenmux" 2>/dev/null; }
  marker() { sed -n '1p' "$tmp/plugin/target/release/.agenmux-version" 2>/dev/null; }

  mkdir -p "$tmp/plugin/target/release"
  # 1. the engine follows the checkout's own version, not the newest release
  set_version 0.1.0
  install_bin v0.1.1
  if [ "$(engine)" = "v0.1.0" ] && [ "$(marker)" = "v0.1.0" ] &&
    [ -x "$tmp/plugin/target/release/agenmux-notifier" ] &&
    [ -f "$tmp/home/Applications/Agenmux.app/Contents/MacOS/agenmux-notifier" ] &&
    [ "$(sed -n '1p' "$tmp/plugin/target/release/.agenmux-latest")" = "v0.1.1" ] &&
    [ "$(sed -n '1p' "$tmp/plugin/target/release/.agenmux-tags")" = "v0.1.1" ]; then
    echo "ok   native-engine-matches-checkout-version"
  else
    echo "FAIL native-engine-matches-checkout-version: got $(engine)/$(marker)"
    fail=1
  fi
  # 2. source ahead of every release must not relabel an older latest binary
  # as matching. With no buildable source in this fixture, installation fails
  # and leaves the prior verified engine/state untouched.
  set_version 0.9.9
  ahead_rc=0
  install_bin v0.1.1 >/dev/null 2>&1 || ahead_rc=$?
  if [ "$ahead_rc" -ne 0 ] && [ "$(engine)" = "v0.1.0" ] && [ "$(marker)" = "v0.0.0" ]; then
    echo "ok   native-engine-refuses-mismatched-latest-release"
  else
    echo "FAIL native-engine-refuses-mismatched-latest-release: rc=$ahead_rc got $(engine)/$(marker)"
    fail=1
  fi
  # 3. rolling the source back pins the matching engine — no extra state
  set_version 0.1.0
  install_bin v0.1.1
  if [ "$(engine)" = "v0.1.0" ] && [ "$(marker)" = "v0.1.0" ]; then
    echo "ok   native-engine-follows-rollback"
  else
    echo "FAIL native-engine-follows-rollback: got $(engine)/$(marker)"
    fail=1
  fi
  # 4. an install with nothing to do still learns what is released. The
  #    regression: the release check sat behind the engine check, so a healthy
  #    up-to-date install had no notice and an empty picker for a whole day.
  rm -f "$tmp/plugin/target/release/.agenmux-latest" \
    "$tmp/plugin/target/release/.agenmux-tags"
  printf 'v0.1.0\n-\n' >"$tmp/plugin/target/release/.agenmux-version"
  install_bin v0.1.1
  if [ "$(sed -n '1p' "$tmp/plugin/target/release/.agenmux-latest")" = "v0.1.1" ] &&
    [ "$(sed -n '1p' "$tmp/plugin/target/release/.agenmux-tags")" = "v0.1.1" ]; then
    echo "ok   release-list-recorded-when-engine-is-current"
  else
    echo "FAIL release-list-recorded-when-engine-is-current: no release list written"
    fail=1
  fi

  # Eligibility is exclusively Rust-owned. Only disabled is a quiet skip.
  # Exercise both successful and failed engine installation through the EXIT
  # hook, with a verified engine still present after a failed refresh.
  printf '#!/usr/bin/env bash\nprintf "engine build failed\\n" >&2\nexit 1\n' >"$tmp/bin/cargo"
  chmod +x "$tmp/bin/cargo"
  eligibility_noise=$'synthetic-private-value\n\033[31muntrusted diagnostic'
  for engine_status in 0 1; do
    if [ "$engine_status" -eq 1 ]; then
      mv "$tmp/downloads/v0.1.0/$package.tar.gz" "$tmp/saved-release.tar.gz"
      touch -t 200001010000 "$tmp/plugin/target/release/.agenmux-version"
    fi
    for eligibility in 0 3 1 2 64 127 255; do
      rm -rf "$tmp/home/Applications/Agenmux.app"
      : >"$tmp/expected-diagnostic"
      if [ "$engine_status" -eq 1 ]; then
        printf 'engine build failed\n' >>"$tmp/expected-diagnostic"
      fi
      case "$eligibility" in
      0 | 3) ;;
      *) printf 'agenmux: notification helper sync skipped (eligibility status %s); run agenmux config check --effective; if unsupported, rebuild the engine and retry installation.\n' "$eligibility" >>"$tmp/expected-diagnostic" ;;
      esac
      eligibility_rc=0
      ELIGIBILITY_STATUS="$eligibility" ELIGIBILITY_NOISE="$eligibility_noise" \
        install_bin v0.1.1 >"$tmp/eligibility-out" 2>"$tmp/eligibility-err" || eligibility_rc=$?
      helper_ok=0
      if [ "$eligibility" -eq 0 ]; then
        [ -x "$tmp/home/Applications/Agenmux.app/Contents/MacOS/agenmux-notifier" ] && helper_ok=1
      else
        [ ! -e "$tmp/home/Applications/Agenmux.app" ] && helper_ok=1
      fi
      if [ "$eligibility_rc" -eq "$engine_status" ] && [ "$helper_ok" -eq 1 ] &&
        [ ! -s "$tmp/eligibility-out" ] &&
        cmp -s "$tmp/expected-diagnostic" "$tmp/eligibility-err"; then
        echo "ok   notification-eligibility-$eligibility-engine-$engine_status-safe-diagnostic-and-sync"
      else
        echo "FAIL notification-eligibility-$eligibility-engine-$engine_status-safe-diagnostic-and-sync"
        fail=1
      fi
    done
  done
  mv "$tmp/saved-release.tar.gz" "$tmp/downloads/v0.1.0/$package.tar.gz"
  touch "$tmp/plugin/target/release/.agenmux-version"

  # 5. a checksum mismatch cannot install or execute the staged engine.
  mk_release v0.2.0
  bad="$tmp/downloads/v0.2.0"
  mkdir -p "$bad/unpack"
  tar -xzf "$bad/$package.tar.gz" -C "$bad/unpack"
  cat >"$bad/unpack/$package/target/release/agenmux" <<SH
#!/usr/bin/env bash
touch "$tmp/executed-unverified"
SH
  chmod +x "$bad/unpack/$package/target/release/agenmux"
  tar -czf "$bad/$package.tar.gz" -C "$bad/unpack" "$package"
  printf '%064d  ./%s.tar.gz\n' 0 "$package" >"$bad/SHA256SUMS"
  set_version 0.2.0
  printf 'v0.2.0\n' >"$tmp/plugin/target/release/.agenmux-latest"
  printf '#!/usr/bin/env bash\nexit 1\n' >"$tmp/bin/cargo"
  chmod +x "$tmp/bin/cargo"
  rm -f "$tmp/plugin/target/release/agenmux" \
    "$tmp/plugin/target/release/agenmux-notifier"
  bad_rc=0
  install_bin v0.2.0 >/dev/null 2>&1 || bad_rc=$?
  if [ "$bad_rc" -ne 0 ] &&
    [ ! -e "$tmp/plugin/target/release/agenmux" ] &&
    [ ! -e "$tmp/executed-unverified" ]; then
    echo "ok   native-engine-rejects-bad-checksum"
  else
    echo "FAIL native-engine-rejects-bad-checksum: rc=$bad_rc bin=$([ -e "$tmp/plugin/target/release/agenmux" ] && echo y || echo n) executed=$([ -e "$tmp/executed-unverified" ] && echo y || echo n)"
    fail=1
  fi

  # 5b. a correctly checksummed archive whose members escape the destination
  #     is refused before extraction.
  unsafe="$tmp/downloads/v0.2.1"
  mkdir -p "$unsafe"
  python3 -c 'import io, sys, tarfile
t = tarfile.open(sys.argv[1], "w:gz")
i = tarfile.TarInfo(sys.argv[2] + "/../../escaped")
i.size = 1
t.addfile(i, io.BytesIO(b"x"))
t.close()' "$unsafe/$package.tar.gz" "$package"
  if command -v sha256sum >/dev/null; then
    (cd "$unsafe" && sha256sum "./$package.tar.gz" >SHA256SUMS)
  else
    (cd "$unsafe" && shasum -a 256 "./$package.tar.gz" >SHA256SUMS)
  fi
  mkdir -p "$tmp/unsafe-dest/inner"
  if ! DOWNLOADS="$tmp/downloads" PATH="$tmp/bin:$PATH" \
    bash "$tmp/plugin/scripts/install-bin.sh" fetch v0.2.1 "$tmp/unsafe-dest/inner" >/dev/null 2>&1 &&
    [ ! -e "$tmp/unsafe-dest/escaped" ] && [ ! -e "$tmp/escaped" ]; then
    echo "ok   native-fetch-rejects-escaping-members"
  else
    echo "FAIL native-fetch-rejects-escaping-members"
    fail=1
  fi

  # 5c. a version switch that lands during the download wins: the installer
  #     neither replaces the engine nor writes state for the old source.
  set_version 0.1.0
  printf 'switched-engine\n' >"$tmp/plugin/target/release/agenmux"
  SWITCH_TO=0.1.1 SWITCH_MANIFEST="$tmp/plugin/Cargo.toml" install_bin v0.1.1 >/dev/null 2>&1
  if [ "$(cat "$tmp/plugin/target/release/agenmux")" = switched-engine ] &&
    [ "$(marker)" = v0.0.0 ]; then
    echo "ok   native-engine-yields-to-concurrent-switch"
  else
    echo "FAIL native-engine-yields-to-concurrent-switch: marker=$(marker)"
    fail=1
  fi

  # 6. with no downloadable release, the same bootstrap installer builds a
  #    minimal checkout through Cargo and leaves an executable engine.
  cargo_plugin="$tmp/cargo-plugin"
  mkdir -p "$cargo_plugin/scripts" "$cargo_plugin/src" "$tmp/offline"
  cp "$DIR/scripts/install-bin.sh" "$DIR/scripts/version.sh" \
    "$DIR/scripts/install-app.sh" "$cargo_plugin/scripts/"
  cat >"$cargo_plugin/Cargo.toml" <<'TOML'
[package]
name = "agenmux"
version = "9.9.9"
edition = "2021"
TOML
  cat >"$cargo_plugin/src/main.rs" <<'RS'
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("agenmux 9.9.9");
    } else if std::env::args().len() == 1 {
        println!("cargo-fallback");
    } else {
        std::process::exit(2);
    }
}
RS
  printf '#!/usr/bin/env bash\nexit 1\n' >"$tmp/offline/curl"
  printf '#!/usr/bin/env bash\nexit 1\n' >"$tmp/offline/git"
  cp "$tmp/bin/uname" "$tmp/offline/uname"
  chmod +x "$tmp/offline/curl" "$tmp/offline/git" "$tmp/offline/uname"
  rustup_home="${RUSTUP_HOME:-$HOME/.rustup}"
  if PATH="$tmp/offline:$HOME/.cargo/bin:$PATH" RUSTUP_HOME="$rustup_home" \
    CARGO_HOME="$tmp/cargo-home" CARGO_TARGET_DIR="$cargo_plugin/target" \
    HOME="$tmp/cargo-home-user" bash "$cargo_plugin/scripts/install-bin.sh" >/dev/null &&
    [ "$("$cargo_plugin/target/release/agenmux")" = cargo-fallback ]; then
    echo "ok   native-engine-cargo-fallback"
  else
    echo "FAIL native-engine-cargo-fallback"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  # codex subjects come from ~/.codex rollouts, not the screen. The regression:
  # only the 20 newest rollouts were searched, so one busy worktree filled the
  # window and every other codex pane showed no subject at all.
  tmp="$(mktemp -d)"
  day="$tmp/home/.codex/sessions/2026/01/01"
  mkdir -p "$day"
  roll() { # <name> <cwd> <first user text>
    printf '{"cwd":"%s","id":"%s"}\n' "$2" "$1" >"$day/rollout-$1.jsonl"
    printf '{"role":"user","content":[{"text":"<environment_context>\\n x"}]}\n' \
      >>"$day/rollout-$1.jsonl"
    printf '{"role":"user","content":[{"text":"%s"}]}\n' "$3" >>"$day/rollout-$1.jsonl"
  }
  # oldest: the only rollout for /want — 25 newer ones for a busy worktree bury it
  roll 000-target /want "the real prompt"
  for i in $(seq -w 1 25); do
    roll "$i-busy" /busy "noise $i"
  done
  # a rollout whose first user message is codex's injected AGENTS.md preamble
  roll 900-agentsmd /withagents "# AGENTS.md instructions for /withagents"
  printf '{"role":"user","content":[{"text":"what the user actually asked"}]}\n' \
    >>"$day/rollout-900-agentsmd.jsonl"
  subj() (
    . "$DIR/agents/codex.conf"
    HOME="$tmp/home" path="$1" bash -c "$SUBJECT_CMD"
  )
  buried="$(subj /want)"
  agentsmd="$(subj /withagents)"
  none="$(subj /no/such/dir)"
  if [ "$buried" = "the real prompt" ] &&
    [ "$agentsmd" = "what the user actually asked" ] &&
    [ -z "$none" ]; then
    echo "ok   codex-subject-survives-a-busy-worktree"
  else
    echo "FAIL codex-subject-survives-a-busy-worktree: buried=[$buried] agentsmd=[$agentsmd] none=[$none]"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin" "$tmp/plugin/scripts" "$tmp/plugin/target/release"
  cp "$DIR/agenmux.tmux" "$tmp/plugin/agenmux.tmux"
  cp "$DIR/scripts/version.sh" "$tmp/plugin/scripts/version.sh"
  cp "$DIR/Cargo.toml" "$tmp/plugin/Cargo.toml"
  version="$(bash "$DIR/scripts/version.sh")"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" AGENMUX_INSTALL_REFRESH=1 bash "$tmp/plugin/agenmux.tmux"
  if grep -Fq 'installation pending' "$tmp/tmux.log" && [ "$(grep -c '^bind-key -T prefix' "$tmp/tmux.log")" -eq 2 ] && ! grep -Eq '^(set-hook|.*@agenmux-prefix-owned)' "$tmp/tmux.log"; then
    echo "ok   pending-engine-has-launchers-without-app-setup"
  else
    echo "FAIL pending-engine-has-launchers-without-app-setup"
    fail=1
  fi
  cat >"$tmp/plugin/target/release/agenmux" <<SH
#!/usr/bin/env bash
case "\$*" in
--version) printf 'agenmux $version\\n' ;;
'setup --if-needed') printf 'setup\\n' >>"$tmp/engine.log"; exit "\${SETUP_STATUS:-0}" ;;
*) exit 2 ;;
esac
SH
  chmod +x "$tmp/plugin/target/release/agenmux"
  printf 'v%s\n-\n' "$version" >"$tmp/plugin/target/release/.agenmux-version"
  TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" AGENMUX_INSTALL_REFRESH=1 bash "$tmp/plugin/agenmux.tmux"
  setup_rc=0
  TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" AGENMUX_INSTALL_REFRESH=1 SETUP_STATUS=2 bash "$tmp/plugin/agenmux.tmux" || setup_rc=$?
  if [ "$(grep -cx setup "$tmp/engine.log")" -eq 2 ] && [ "$setup_rc" -eq 2 ] && grep -Fq 'setup failed' "$tmp/tmux.log" && [ "$(grep -c '^bind-key -T prefix' "$tmp/tmux.log")" -eq 6 ] && ! grep -q '@agenmux-prefix-owned' "$tmp/tmux.log"; then
    echo "ok   verified-engine-owns-setup-and-bootstrap-reports-failure"
  else
    echo "FAIL verified-engine-owns-setup-and-bootstrap-reports-failure"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  # An executable from the previous source revision is not ready merely because
  # it reports the same Cargo version. Activation must wait for the installer
  # before invoking a newly introduced native command such as `toggle`.
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/plugin/scripts" "$tmp/plugin/target/release" "$tmp/bin"
  cp "$DIR/agenmux.tmux" "$tmp/plugin/agenmux.tmux"
  cp "$DIR/scripts/version.sh" "$tmp/plugin/scripts/version.sh"
  cp "$DIR/Cargo.toml" "$tmp/plugin/Cargo.toml"
  version="$(bash "$DIR/scripts/version.sh")"
  cat >"$tmp/plugin/target/release/agenmux" <<SH
#!/usr/bin/env bash
if [ "\${1:-}" = --version ]; then printf 'agenmux $version\\n'; else printf 'old %s\\n' "\$*" >>"$tmp/runtime.log"; exit 2; fi
SH
  chmod +x "$tmp/plugin/target/release/agenmux"
  printf 'v%s\nstale-revision\n' "$version" >"$tmp/plugin/target/release/.agenmux-version"
  cat >"$tmp/plugin/scripts/install-bin.sh" <<SH
#!/usr/bin/env bash
printf 'install\\n' >>"$tmp/runtime.log"
cat >"$tmp/plugin/target/release/agenmux" <<'BIN'
#!/usr/bin/env bash
case "\${1:-}" in
--version) printf 'agenmux $version\\n' ;;
setup|toggle) printf 'new %s\\n' "\$*" >>"$tmp/runtime.log" ;;
*) exit 2 ;;
esac
BIN
chmod +x "$tmp/plugin/target/release/agenmux"
printf 'v$version\\n-\\n' >"$tmp/plugin/target/release/.agenmux-version"
SH
  chmod +x "$tmp/plugin/scripts/install-bin.sh"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
case "$*" in
  "show-option -gqv @agenmux-bin") ;;
  "wait-for -L agenmux-install"|"wait-for -U agenmux-install") exit 0 ;;
esac
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  if PATH="$tmp/bin:$PATH" bash "$tmp/plugin/agenmux.tmux" activate popup exact-client &&
    grep -qx install "$tmp/runtime.log" &&
    grep -qx 'new toggle popup exact-client' "$tmp/runtime.log" &&
    ! grep -q '^old ' "$tmp/runtime.log"; then
    echo "ok   stale-binary-activation-waits-for-matching-engine"
  else
    echo "FAIL stale-binary-activation-waits-for-matching-engine"
    cat "$tmp/runtime.log" 2>/dev/null || true
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && command -v tmux >/dev/null; then
  # A live server can retain indexed moving-sidebar hooks after updating the
  # plugin source. Sourcing the new entrypoint must purge all three.
  tmp="$(mktemp -d)"
  socket="agenmux-hook-upgrade-$$"
  tmux -L "$socket" -f /dev/null new-session -d
  for hook in after-select-window client-session-changed session-window-changed; do
    tmux -L "$socket" set-hook -g "${hook}[42]" 'display-message stale-agenmux-hook'
  done
  # A configured path is version-verified without relying on ignored installer
  # state beside target/release; BIN itself was built above when no override exists.
  cp "$BIN" "$tmp/agenmux"
  chmod +x "$tmp/agenmux"
  tmux -L "$socket" set-option -g @agenmux-bin "$tmp/agenmux"
  tmux -L "$socket" run-shell "bash '$DIR/agenmux.tmux'"
  stale="$(tmux -L "$socket" show-hooks -g 2>/dev/null | grep -F '[42]' || true)"
  setup_version="$(tmux -L "$socket" show-option -gqv @agenmux-nav-version)"
  configured_bin="$(tmux -L "$socket" show-option -gqv @agenmux-bin)"
  if [ -z "$stale" ] && [ -n "$setup_version" ] &&
    [ "$configured_bin" = "$tmp/agenmux" ]; then
    echo "ok   entrypoint-removes-legacy-follow-hooks"
  else
    echo "FAIL entrypoint-removes-legacy-follow-hooks: hooks=[$stale] setup=[$setup_version] bin=[$configured_bin]"
    fail=1
  fi
  tmux -L "$socket" kill-server 2>/dev/null || true
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && command -v tmux >/dev/null; then
  # A tmux server started from a Rex block hands its jobs REX_SESSION. With a
  # Rex server up too, a job, in no pane, still belongs to tmux.
  tmp="$(mktemp -d)"
  socket="agenmux-rex-env-$$"
  printf '#!/bin/sh\ncase "$*" in *whoami*) exit 0 ;; esac\nexit 1\n' >"$tmp/rex"
  chmod +x "$tmp/rex"
  env -u AGENMUX_MUX REX_SESSION=session:stale REX_BLOCK=block:stale \
    AGENMUX_REX="$tmp/rex" AGENMUX_RUNTIME_DIR="$tmp" \
    tmux -L "$socket" -f /dev/null new-session -d
  # through files: tmux 3.4 prints none of a command-line run-shell's output
  tmux -L "$socket" run-shell "'$BIN' list >/dev/null 2>'$tmp/err'; echo \$? >'$tmp/code'"
  if [ "$(cat "$tmp/code" 2>/dev/null)" = 0 ]; then
    echo "ok   tmux-job-with-rex-env-resolves-tmux"
  else
    echo "FAIL tmux-job-with-rex-env-resolves-tmux: [$(cat "$tmp/code" 2>/dev/null)] $(head -c 300 "$tmp/err" 2>/dev/null)"
    fail=1
  fi
  tmux -L "$socket" kill-server 2>/dev/null || true
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
[ "$1" != -u ] || shift # agenmux always passes -u first
printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
case "$*" in
  "show-option -gqv @agenmux-on") printf '1\n' ;;
  "list-windows -a -F "*window_panes*) printf '@sb|1|s1\n' ;;
  "list-panes -t @sb -f "*" -F #{pane_id}") printf '%%1\n' ;;
  "list-clients "*"-F #{client_name}") printf 'c1\n' ;;
  "display-message -p -c c1 #{window_id}") printf '@other\n' ;;
  "list-windows -t s1 -F "*window_last_flag*) printf '@sb|0\n@last|1\n' ;;
  "list-windows -t s1 -F #{window_id}") printf '@sb\n@last\n' ;;
esac
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" "$BIN" pane-orphan
  # The lookup proves the client check ran; without it no move is vacuous.
  if ! grep -Fqx 'display-message -p -c c1 #{window_id}' "$tmp/tmux.log" ||
    grep -Eq '^(switch-client|last-window|next-window)' "$tmp/tmux.log"; then
    echo "FAIL orphan-does-not-move-unstranded-client: moved focus from another window"
    cat "$tmp/tmux.log"
    fail=1
  else
    echo "ok   orphan-does-not-move-unstranded-client"
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
[ "$1" != -u ] || shift # agenmux always passes -u first
printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
case "$*" in
  "show-option -gqv @agenmux-on") printf '1\n' ;;
  "list-windows -a -F "*window_panes*) printf '@sb|1|s1\n' ;;
  "list-panes -t @sb -f "*" -F #{pane_id}") printf '%%1\n' ;;
  "list-clients "*"-F #{client_name}") printf 'c1\n' ;;
  "display-message -p -c c1 #{window_id}") printf '@sb\n' ;;
  "list-windows -t s1 -F "*window_last_flag*) printf '@sb|0\n@last|1\n' ;;
  "list-windows -t s1 -F #{window_id}") printf '@sb\n@last\n' ;;
esac
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" "$BIN" pane-orphan
  if grep -q '^switch-client -c c1 -t @last$' "$tmp/tmux.log" &&
    ! grep -Eq '^(last-window|next-window|switch-client -l|switch-client -p)' "$tmp/tmux.log"; then
    echo "ok   orphan-moves-only-stranded-client"
  else
    echo "FAIL orphan-moves-only-stranded-client: did not target stranded client safely"
    cat "$tmp/tmux.log"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
[ "$1" != -u ] || shift # agenmux always passes -u first
printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
case "$*" in
  "show-options -g") printf '@agenmux-width 41\n@agenmux-height 19\n' ;;
  "show-option -gqv @agenmux-width") printf '41\n' ;;
  "show-option -gqv @agenmux-height") printf '19\n' ;;
  display-popup*) exit 0 ;;
  *) exit 0 ;;
esac
SH
  chmod +x "$tmp/bin/tmux"
  TMUX_STUB_LOG="$tmp/tmux.log" TMPDIR="$tmp" PATH="$tmp/bin:$PATH" \
    "$BIN" toggle popup popup-client &
  pid=$!
  waited=0
  while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 20 ]; do
    sleep 0.05
    waited=$((waited + 1))
  done
  owner_ok=0
  if grep -Fq -- '-c popup-client' "$tmp/tmux.log" &&
    grep -Fq -- '-e AGENMUX_POPUP_CLIENT=popup-client' "$tmp/tmux.log" &&
    grep -Fq -- '-w 41 -h 19' "$tmp/tmux.log"; then
    owner_ok=1
  fi
  if kill -0 "$pid" 2>/dev/null; then
    echo "FAIL popup-exits-when-helper-exits: toggle loop kept stale pin"
    kill "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    fail=1
  elif [ "$owner_ok" -ne 1 ]; then
    echo "FAIL popup-exits-when-helper-exits: popup owner was not propagated"
    cat "$tmp/tmux.log"
    wait "$pid"
    fail=1
  else
    wait "$pid"
    echo "ok   popup-exits-when-helper-exits"
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
[ "$1" != -u ] || shift # agenmux always passes -u first
printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
case "$*" in
  "show-options -g") printf '@agenmux-width present\n' ;;
  "show-option -gqv @agenmux-width")
    count="$(grep -c '^display-popup' "$TMUX_STUB_LOG")"
    case "$count" in 0) printf '41\n' ;; 1) printf '45\n' ;; *) printf 'invalid\n' ;; esac
    ;;
  "list-clients -f "*) printf '20|newest-client\n' ;;
  display-popup*)
    count="$(grep -c '^display-popup' "$TMUX_STUB_LOG")"
    [ "$count" -gt 2 ] || printf '%%42\n' >"$TMPDIR/agenmux-pin.jump"
    ;;
esac
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  TMUX_STUB_LOG="$tmp/tmux.log" TMPDIR="$tmp" PATH="$tmp/bin:$PATH" \
    "$BIN" toggle popup popup-client
  popups="$(grep -c '^display-popup' "$tmp/tmux.log")"
  owner_popups="$(grep '^display-popup' "$tmp/tmux.log" | grep -Fc -- '-c popup-client')"
  if [ "$popups" -eq 3 ] && [ "$owner_popups" -eq 3 ] &&
    [ "$(grep '^display-popup' "$tmp/tmux.log" | grep -c -- ' -w 41 ')" -eq 1 ] &&
    [ "$(grep '^display-popup' "$tmp/tmux.log" | grep -c -- ' -w 45 ')" -eq 2 ] &&
    grep -Fq 'switch-client -c popup-client -t %42' "$tmp/tmux.log" &&
    ! grep -Fq 'switch-client -c newest-client' "$tmp/tmux.log" &&
    grep -Fq 'select-window -t %42' "$tmp/tmux.log" &&
    grep -Fq 'select-pane -t %42' "$tmp/tmux.log"; then
    echo "ok   popup-jump-keeps-owner-and-last-valid-live-width"
  else
    echo "FAIL popup-jump-keeps-owner"
    cat "$tmp/tmux.log"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
[ "$1" != -u ] || shift # agenmux always passes -u first
if [ "$1" = "kill-pane" ]; then
  printf '%s\n' "$*" >> "$TMUX_STUB_LOG"
fi
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  touch "$tmp/pin"
  TMUX_STUB_LOG="$tmp/tmux.log" TMPDIR="$tmp" PATH="$tmp/bin:$PATH" \
    AGENMUX_PIN="$tmp/pin" TMUX_PANE="%%99" "$BIN" sidebar >/dev/null 2>&1 &
  pid=$!
  sleep 0.1
  kill -TERM "$pid" 2>/dev/null || true
  waited=0
  while kill -0 "$pid" 2>/dev/null && [ "$waited" -lt 20 ]; do
    sleep 0.05
    waited=$((waited + 1))
  done
  if [ -e "$tmp/pin" ]; then
    echo "FAIL popup-sidebar-signal-removes-pin: stale popup pin remained"
    fail=1
  elif grep -q 'kill-pane' "$tmp/tmux.log" 2>/dev/null; then
    echo "FAIL popup-sidebar-signal-removes-pin: popup cleanup created a real pane"
    fail=1
  else
    echo "ok   popup-sidebar-signal-removes-pin"
  fi
  kill "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  cat >"$tmp/bin/tmux" <<'SH'
#!/usr/bin/env bash
exit 0
SH
  chmod +x "$tmp/bin/tmux"
  touch "$tmp/pin"
  printf '\004' | TMPDIR="$tmp" PATH="$tmp/bin:$PATH" \
    AGENMUX_PIN="$tmp/pin" TMUX_PANE="%%99" "$BIN" sidebar >/dev/null 2>&1
  if [ -e "$tmp/pin" ]; then
    echo "FAIL popup-sidebar-ctrl-d-removes-pin: stale popup pin remained"
    fail=1
  else
    echo "ok   popup-sidebar-ctrl-d-removes-pin"
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  # TMUX set but naming no socket: tmux would fall back to the default server.
  # toggle must refuse before it issues a single tmux command.
  tmp="$(mktemp -d)"
  mkdir -p "$tmp/bin"
  printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*" >> "$TMUX_STUB_LOG"\nexit 0\n' >"$tmp/bin/tmux"
  chmod +x "$tmp/bin/tmux"
  : >"$tmp/tmux.log"
  TMUX=',,0' TMUX_STUB_LOG="$tmp/tmux.log" PATH="$tmp/bin:$PATH" \
    "$BIN" toggle split 2>/dev/null
  rc=$?
  if [ "$rc" -eq 1 ] && [ ! -s "$tmp/tmux.log" ]; then
    echo "ok   toggle-refuses-malformed-tmux-env"
  else
    echo "FAIL toggle-refuses-malformed-tmux-env: rc=$rc"
    cat "$tmp/tmux.log"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && command -v tmux >/dev/null && [ -x "$BIN" ]; then
  # mirror mode end to end: startup creates only the focused mirror, the first
  # visit adds each hidden window lazily, later switches cause no layout bump,
  # new windows get a mirror via hook, and q tears everything down.
  # NOTE: must pin @agenmux-bin to $BIN — on CI the build lives at the
  # musl target path, and target/release/ holds the DOWNLOADED old release
  # (auto-install test side effect) which lacks the mirror/daemon commands.
  BIN_ABS="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
  tmp="$(mktemp -d)"
  # Match the runtime's -u. In the C locale tmux replaces tab delimiters
  # with underscores, merging the pane id and title into a single field.
  T="tmux -u -S $tmp/sock -f /dev/null"
  mkdir -p "$tmp/bin"
  printf '#!/bin/sh\nwhile :; do sleep 10; done\n' >"$tmp/claude"
  chmod +x "$tmp/claude"
  printf '#!/bin/sh\nexec %s -S %s "$@"\n' "$(command -v tmux)" "$tmp/sock" \
    >"$tmp/bin/tmux"
  chmod +x "$tmp/bin/tmux"
  TMPDIR="$tmp" $T new-session -d -s t -x 200 -y 50 'exec sleep 60'
  $T new-window -t t: 'exec sleep 60'
  $T set-option -g @agenmux-bin "$BIN_ABS"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" PATH="$tmp/bin:$PATH" AGENMUX_DIR="$DIR" \
    "$BIN_ABS" toggle split
  sleep 2
  mirrors=0
  readers=0
  for w in $($T list-windows -t t -F '#{window_id}'); do
    pane_info="$($T list-panes -t "$w" -F '#{pane_title} #{pane_pid}' |
      awk '$1 == "agenmux" { print; exit }')"
    if [ -n "$pane_info" ]; then
      mirrors=$((mirrors + 1))
      [ "${pane_info##* }" -gt 0 ] && readers=$((readers + 1))
    fi
  done
  focus_kept=0
  [ "$($T display-message -p -t t: '#{pane_title}')" != agenmux ] && focus_kept=1
  keys_ok=0
  $T list-keys -T agenmux | grep -Fq "key 'close'" && keys_ok=1
  control="$($T show-option -gqv @agenmux-control-client)"
  control_ok=0
  [ -n "$control" ] &&
    $T list-clients -F '#{client_name}' | grep -Fxq "$control" &&
    control_ok=1
  # Warm the hidden window once; its lazy split is the only expected reflow.
  $T last-window -t t
  for _ in $(tries 40); do
    [ "$($T list-panes -a -F '#{pane_title}' | grep -cx agenmux)" -eq 2 ] && break
    sleep 0.05
  done
  before="$($T list-windows -t t -F '#{window_id} #{window_layout}')"
  $T last-window -t t
  $T last-window -t t
  sleep 0.5
  after="$($T list-windows -t t -F '#{window_id} #{window_layout}')"
  live_sidebar="$($T list-panes -t t: -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 == "agenmux" { print $1; exit }')"
  live_frame=""
  for _ in $(tries 40); do
    live_frame="$($T capture-pane -p -t "$live_sidebar")"
    printf '%s\n' "$live_frame" | grep -Fq agenmux && break
    sleep 0.1
  done
  $T new-window -t t: "sh -c 'sleep 1; exec \"$tmp/claude\"'"
  neww="$($T display-message -p -t t: '#{window_id}')"
  new_ok=0
  delayed_frame=""
  for _ in $(tries 50); do
    delayed_sidebar="$($T list-panes -t "$neww" -F '#{pane_id}	#{pane_title}' |
      awk -F'\t' '$2 == "agenmux" { print $1; exit }')"
    if [ -n "$delayed_sidebar" ]; then
      new_ok=1
      delayed_frame="$($T capture-pane -p -t "$delayed_sidebar" -S -)"
      printf '%s\n' "$delayed_frame" | grep -Fq claude && break
    fi
    sleep 0.1
  done
  # concurrent adds must not double-split. One window switch fires two [43]
  # hooks, so racing pane-add commands are routine, and a check-then-split
  # without the native lock would let every one of them through.
  racew="$($T new-window -d -a -t t: -P -F '#{window_id}' 'exec sleep 60')"
  $T list-panes -t "$racew" -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 == "agenmux" { print $1 }' |
    while read -r p; do $T kill-pane -t "$p"; done
  for _ in 1 2 3 4 5 6 7 8; do
    env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" PATH="$tmp/bin:$PATH" \
      "$BIN_ABS" pane-add "$racew" &
  done
  wait
  raced="$($T list-panes -t "$racew" -F '#{pane_title}' | grep -cx agenmux)"
  $T kill-window -t "$racew"

  mir="$($T list-panes -t t: -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 == "agenmux" { print $1; exit }')"
  # Dragging one mirror's border adopts the width everywhere through the
  # daemon's window-layout-changed handling.
  $T resize-pane -t "$mir" -x 45
  # the drag guard needs two same-window-size measures (2s scan apart) when
  # the resized mirror lives in a window created moments ago
  for _ in $(tries 40); do
    widths="$($T list-panes -a -F '#{pane_title}	#{pane_width}' |
      awk -F'\t' '$1 == "agenmux" { print $2 }' | sort -u | tr -d '\n')"
    optw="$($T show-option -gqv @agenmux-width)"
    [ "$widths" = 45 ] && [ "$optw" = 45 ] && break
    sleep 0.1
  done
  # closing the last real pane hands all its columns to the mirror without
  # changing the window size — that must NOT read as a border drag (the pane
  # count changed), or the full window width gets adopted globally
  $T new-window -t t: 'exec sleep 60'
  sleep 4 # mirror via hook + a daemon baseline measure with both panes open
  closew="$($T display-message -p -t t: '#{window_id}')"
  agentp="$($T list-panes -t "$closew" -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 != "agenmux" { print $1; exit }')"
  $T kill-pane -t "$agentp"
  sleep 4
  optw2="$($T show-option -gqv @agenmux-width)"
  # a layout change can stack the mirror above the agent pane instead: it then
  # spans the full window width with the pane count unchanged, and that must
  # NOT read as a border drag either
  $T new-window -t t: 'exec sleep 60'
  sleep 4 # mirror via hook + a daemon baseline measure with both panes open
  flipw="$($T display-message -p -t t: '#{window_id}')"
  $T select-layout -t "$flipw" even-vertical
  sleep 4
  optw3="$($T show-option -gqv @agenmux-width)"
  flipped="$($T list-panes -t "$flipw" -F '#{pane_title}	#{pane_width}' |
    awk -F'\t' '$1 == "agenmux" { print $2; exit }')"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key q
  sleep 0.2
  stayed="$($T list-panes -a -F '#{pane_title}' 2>/dev/null | grep -cx agenmux)"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key close
  # Teardown of every mirror can outlast a fixed pause on a slow runner; wait
  # for the panes and the frame file to go instead.
  for _ in $(tries 100); do
    left="$($T list-panes -a -F '#{pane_title}' 2>/dev/null | grep -cx agenmux)"
    [ "$left" -eq 0 ] && [ -z "$(find "$tmp" -name 'agenmux-frame-%*' -type p -print -quit)" ] && break
    sleep 0.1
  done
  if [ "$mirrors" -eq 1 ] && [ "$readers" -eq 1 ] && [ "$focus_kept" -eq 1 ] &&
    [ "$keys_ok" -eq 1 ] && [ "$control_ok" -eq 1 ] && [ "$stayed" -gt 0 ] &&
    printf '%s\n' "$live_frame" | grep -Fq agenmux &&
    [ "$before" = "$after" ] && [ "$new_ok" -eq 1 ] &&
    printf '%s\n' "$delayed_frame" | grep -Fq claude &&
    [ "$raced" -eq 1 ] && [ "$widths" = 45 ] && [ "$optw" = 45 ] &&
    [ "$optw2" = 45 ] && [ "$optw3" = 45 ] && [ "$flipped" = 200 ] &&
    [ "$left" -eq 0 ] && [ -z "$(find "$tmp" -name 'agenmux-frame-%*' -type p -print -quit)" ]; then
    echo "ok   mirror-mode-no-bump-lifecycle"
  else
    echo "FAIL mirror-mode-no-bump-lifecycle: mirrors=$mirrors readers=$readers focus=$focus_kept keys=$keys_ok control=$control_ok stayed=$stayed live=$([ -n "$live_frame" ] && echo y || echo n) layout-same=$([ "$before" = "$after" ] && echo y || echo n) new=$new_ok delayed=$([ -n "$delayed_frame" ] && printf '%s\n' "$delayed_frame" | grep -Fq claude && echo y || echo n) raced=$raced widths=$widths optw=$optw optw2=$optw2 optw3=$optw3 flipped=$flipped left=$left"
    fail=1
  fi
  $T kill-server 2>/dev/null || true
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && command -v tmux >/dev/null && [ -x "$BIN" ]; then
  # A control-mode attach (the status fallback scan) must not run pane-add,
  # and once the daemon dies without its teardown the next stale-cache status
  # call reaps its frozen sidebars and ownership instead of leaving them on.
  BIN_ABS="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
  tmp="$(mktemp -d)"
  T="tmux -u -S $tmp/sock -f /dev/null"
  mkdir -p "$tmp/bin"
  printf '#!/bin/sh\nexec %s -S %s "$@"\n' "$(command -v tmux)" "$tmp/sock" \
    >"$tmp/bin/tmux"
  chmod +x "$tmp/bin/tmux"
  TMPDIR="$tmp" $T new-session -d -s t -x 200 -y 50 'exec sleep 60'
  $T set-option -g @agenmux-bin "$BIN_ABS"
  run() { env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" PATH="$tmp/bin:$PATH" AGENMUX_DIR="$DIR" "$BIN_ABS" "$@"; }
  run toggle split
  sleep 2
  # a session no real client has visited has no sidebar yet
  $T new-session -d -s o 'exec sleep 60'
  printf 'detach-client\n' | $T -C attach -f no-output -t o >/dev/null
  sleep 1
  control_split="$($T list-panes -t o: -F '#{pane_title}' | grep -cx agenmux)"
  control="$($T show-option -gqv @agenmux-control-client)"
  daemon="$(ps -o ppid= -p "$($T list-clients -F '#{client_name} #{client_pid}' |
    awk -v c="$control" '$1 == c { print $2 }')" | tr -d ' ')"
  kill -9 "$daemon" 2>/dev/null
  for _ in $(tries 40); do
    $T list-clients -F '#{client_name}' | grep -Fxq "$control" || break
    sleep 0.05
  done
  find "$tmp" -name agenmux-scan-cache -exec rm -f {} +
  run status >/dev/null
  on_after="$($T show-option -gqv @agenmux-on)"
  left="$($T list-panes -a -F '#{pane_title}' | grep -cx agenmux)"
  if [ -n "$control" ] && [ -n "$daemon" ] && [ "$control_split" -eq 0 ] &&
    [ -z "$on_after" ] && [ "$left" -eq 0 ]; then
    echo "ok   dead-daemon-reaped-without-control-pane-add"
  else
    echo "FAIL dead-daemon-reaped-without-control-pane-add: control=$control daemon=$daemon control_split=$control_split on=$on_after left=$left"
    fail=1
  fi
  $T kill-server 2>/dev/null || true
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && command -v tmux >/dev/null && [ -x "$BIN" ]; then
  # Full-screen overlays block the normal scan loop while waiting for a key.
  # They must still render through the visible pane writer and accept keys
  # through the daemon FIFO.
  BIN_ABS="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
  tmp="$(mktemp -d)"
  T="tmux -u -S $tmp/sock -f /dev/null"
  mkdir -p "$tmp/bin"
  printf '#!/bin/sh\nexec %s -S %s "$@"\n' "$(command -v tmux)" "$tmp/sock" \
    >"$tmp/bin/tmux"
  chmod +x "$tmp/bin/tmux"
  printf '#!/bin/sh\nwhile :; do sleep 10; done\n' >"$tmp/codex"
  chmod +x "$tmp/codex"
  TMPDIR="$tmp" $T new-session -d -s t -x 200 -y 50 "$tmp/codex"
  $T new-window -t t: "$tmp/codex"
  $T set-option -g @agenmux-bin "$BIN_ABS"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" PATH="$tmp/bin:$PATH" AGENMUX_DIR="$DIR" \
    "$BIN_ABS" toggle split
  sleep 2
  mirrors() { $T list-panes -a -F '#{pane_title}' 2>/dev/null | grep -cx agenmux; }
  mir="$($T list-panes -t t: -F '#{pane_id}	#{pane_title}' |
    awk -F'\t' '$2 == "agenmux" { print $1; exit }')"
  opened="$(mirrors)"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key help
  sleep 1
  help_alive="$(mirrors)"
  help_frame="$($T capture-pane -p -t "$mir")"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key space
  sleep 1
  list_before="$($T capture-pane -p -t "$mir")"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key versions
  sleep 3
  vers_alive="$(mirrors)"
  vers_frame="$($T capture-pane -p -t "$mir")"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key close
  sleep 1
  list_after="$($T capture-pane -p -t "$mir")"
  env TMPDIR="$tmp" TMUX="$tmp/sock,0,0" "$BIN_ABS" key j
  sleep 1
  list_moved="$($T capture-pane -p -t "$mir")"
  if [ "$opened" -eq 1 ] && [ "$help_alive" -eq 1 ] && [ "$vers_alive" -eq 1 ] &&
    printf '%s\n' "$help_frame" | grep -Fq 'press any key to return' &&
    printf '%s\n' "$vers_frame" | grep -Eq 'no releases found|↵ switch' &&
    printf '%s\n' "$list_before" | grep -Fq codex &&
    [ "$list_after" = "$list_before" ] &&
    ! printf '%s\n' "$list_moved" | grep -Fq '❯'; then
    echo "ok   overlays-render-in-sidebar-panes"
  else
    echo "FAIL overlays-render-in-sidebar-panes: opened=$opened help=$help_alive versions=$vers_alive list=[$list_before/$list_after/$list_moved]"
    fail=1
  fi
  $T kill-server 2>/dev/null || true
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ] && [ "$(uname -s)" = Darwin ] &&
  [ -x "$DIR/target/release/agenmux-notifier" ]; then
  # install-app.sh must assemble a signed Agenmux.app around the notifier
  tmp="$(mktemp -d)"
  plist="$tmp/apps/Agenmux.app/Contents/Info.plist"
  mkdir -p "$tmp/apps/AgentsMon.app"
  if AGENMUX_NOTIFIER_BIN="$DIR/target/release/agenmux-notifier" \
    bash "$DIR/scripts/install-app.sh" --quiet "$tmp/apps" >/dev/null 2>&1 &&
    [ -x "$tmp/apps/Agenmux.app/Contents/MacOS/agenmux-notifier" ] &&
    cmp -s "$DIR/site/favicon.icns" \
      "$tmp/apps/Agenmux.app/Contents/Resources/Agenmux.icns" &&
    [ ! -e "$tmp/apps/AgentsMon.app" ] &&
    grep -q 'io.github.snirt.agenmux' "$plist" &&
    grep -q 'Agenmux.icns' "$plist" &&
    grep -q 'LSUIElement' "$plist" &&
    codesign --verify "$tmp/apps/Agenmux.app" 2>/dev/null; then
    echo "ok   install-app-assembles-signed-bundle"
  else
    echo "FAIL install-app-assembles-signed-bundle"
    fail=1
  fi
  rm -rf "$tmp"
fi
if [ "$fail" -eq 0 ]; then
  AGENMUX_BIN="$BIN" bash "$DIR/tests/sh/polling.sh" || fail=1
fi
if [ "$fail" -eq 0 ]; then
  AGENMUX_BIN="$BIN" bash "$DIR/tests/sh/navigation.sh" || fail=1
fi
if [ "$fail" -eq 0 ]; then
  AGENMUX_BIN="$BIN" bash "$DIR/tests/sh/daemon-orphan.sh" || fail=1
fi
if [ "$fail" -eq 0 ]; then
  AGENMUX_BIN="$BIN" bash "$DIR/tests/sh/daemon-stall.sh" || fail=1
fi
exit $fail
