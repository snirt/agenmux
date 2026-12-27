# Development

## Tests

```sh
cargo test --locked  # Rust unit and integration tests, including detection fixtures
tests/run.sh         # shell, Lua and private tmux checks
make container-test  # release smoke and source build with tmux 3.7b
```

Cargo discovers the integration suites in `tests/*.rs`. `tests/run.sh`
runs scripts from `tests/sh/` and the Rex layout checks in `tests/rex/`.
`tests/rex/width-live.sh` is a separate interactive test that moves the
focused Rex window and adjusts sidebar widths.

## Development environments

| Build file | Commands | Purpose |
| --- | --- | --- |
| `Containerfile` | `make container-*` | Run the same Rust and tmux 3.7b environment as CI in Docker or Podman. Use it for release, plugin and installer checks. |
| `scripts/Dockerfile.dev` | `make dev-docker` | Work interactively with Pi, Node.js, Rust and the distribution's tmux in Docker. Cargo downloads and builds persist in named volumes. |

For live development without overwriting the installed release binary:

```sh
make dev-use                                # run this checkout on the host tmux server
make dev-docker                             # run this checkout with Pi in Docker
make dev-docker REF=master                  # clone and run GitHub master in Docker
make dev-docker REF=my-feature              # clone and run a pushed branch in Docker
make dev-docker TMUX_CONFIG=/path/to/tmux.conf # override host tmux config path
make dev-stop                               # restore the existing release binary
```

`dev-use` builds with mise-managed `rust@latest`. `dev-use` and `dev-stop`
preserve sidebar state. Debug builds show `agenmux dev (YYYY-MM-DD HH:MM)`
with the local build time. `dev-stop` restores the existing local release
binary; it does not download a newer GitHub release. Docker copies
`~/.tmux.conf` into the disposable container by default; set `TMUX_CONFIG` to override its path. Docker drops
host-specific `agenmux.tmux`/`agents-mon.tmux` bootstrap lines and runs the
installer wizard against a writable copy. It does not edit the host config.
Other host-only plugin paths need matching mounts.

### CI and installer checks

```sh
make container-test          # run tests/sh/sanity.sh on the baked checkout
make container-use           # open the current checkout in a tmux session
make container-install       # try the public website installer in a clean HOME
make container-install-local # try this checkout's installer before deployment
```

The OCI harness accepts Docker or Podman (override detection with
`CONTAINER_ENGINE=podman`). `container-test` builds one pinned image containing
the exact checkout and tmux 3.7b, then runs the release and real-tmux sanity
checks. `container-use` bind-mounts the current checkout, builds
it in an isolated target directory, and attaches to a disposable tmux session
starting in a real shell with a mock Codex agent in a second window. Press
`prefix + A` to exercise the sidebar, then use
`cc` for a window or `cs` for a session. `container-install` instead starts a
clean disposable HOME and runs the public website installer in its shell so its
prompts, clone, binary verification, tmux.conf update, and reload can be exercised
end to end. `container-install-local` uses this checkout's `install.sh` in the same
harness, allowing installer changes to be tested before the website is deployed.
GitHub Actions uses the baked image without a bind mount, so CI always
tests the baked commit. Network access is
required for the release smoke checks. Rust integration tests also create private
tmux servers for exact-client, pane lifecycle, setup, toggle, and release behavior.
The image runs under `C.UTF-8` so tmux preserves the sidebar's Unicode glyphs;
the terminal itself still renders them and must use a Nerd Font for private-use icons.

Any interactive container target can start from a local tmux config:

```sh
AGENMUX_CONTAINER_TMUX_CONF=~/.tmux.conf make container-use
```

The file is mounted read-only, copied into the disposable HOME, and never modified
on the host. The same variable works with `container-install` and
`container-install-local`; installer edits affect only the copy.
Host-specific `default-shell` and `default-command` entries are replaced with
`/bin/bash` and an empty default command inside the disposable copy, so macOS paths
such as `/opt/homebrew/bin/nu` cannot prevent Linux panes from starting.
Existing `agenmux`/`agents-mon`, TPM runner, and `@plugin` lines are also removed
from the disposable copy so the harness exercises a clean install and cannot retain
bindings or plugin-manager commands that point to host-only paths. Choose launcher
keys again when the installer prompts.

Runtime shell is limited to five entrypoints: `agenmux.tmux` is TPM/pre-binary bootstrap,
`scripts/install-bin.sh` installs and verifies the engine,
`scripts/install-app.sh` packages the macOS notification app,
`scripts/version.sh` validates manifest/release versions, and
`scripts/container-entrypoint.sh` drives the OCI test harness. The other `scripts/` files are
release and dev tooling. All plugin runtime behavior lives in Rust.

## Fixtures

`tests/fixtures/<agent>/<state>[-N].txt` holds a reviewed screen, with an
optional matching `.title`. For example, `claude/working-2.txt` pairs with
`claude/working-2.title`. Most screens come from `tmux capture-pane -p`;
some hard-to-trigger states use synthetic examples. See
[Adding an agent](../CONTRIBUTING.md#adding-an-agent) for capture and
sanitization steps. `tests/fixtures/sidebar/` holds the renderer snapshots.

## Runtime architecture

Modules with children use `foo.rs` beside `foo/`. The sidebar event loop
coordinates scans, key dispatch and repaint requests. `sidebar/selection.rs`
tracks the cursor and marks across changes to the visible list.
`sidebar/animation.rs` schedules indicator and text frames for visible
rows; `sidebar/render.rs` owns layout and decides when a row patch is safe.
`input.rs` defines commands and sequences; `input/` handles terminal state,
decoding and FIFO transport. The CLI and overlays use `app_config` for
settings and edits, and `release` for cached tags and version comparisons.

The Rust engine is the sole runtime implementation. It runs the scan/sidebar
hot path with one persistent tmux control-mode connection. Pane output from the
attached session invalidates cached screens and triggers a scan no more often
than every 500 ms. Inventory and background sessions are still reconciled every
two seconds, and attached-session screens are recaptured at least every ten
seconds; silence is never treated as an agent state. A key arriving mid-scan
stops the capture loop: panes not yet recaptured keep their last screen and
are refreshed on the next output scan. In Rex the daemon follows Rex's event
stream instead (layout, focus, title and process changes); Rex reports no
terminal output, so screens refresh on the periodic scan. Direct `scan`/`list`
commands always take a fresh snapshot. The plugin downloads and verifies a
prebuilt binary automatically; if one is unavailable and
[cargo](https://rustup.rs) is installed, it builds the engine in the background. `make build` does the same
by hand, and `@agenmux-bin` overrides the binary path. Agent detection stays
in `agents/*.conf`, so adding or tuning agents never needs a rebuild. Building
on macOS needs rustc 1.90 or newer (for the native notification helper).

Sidebar (`split`) mode creates and live-renders the focused window before open
returns. Other windows receive panes lazily when a real client visits them, so
startup cost does not grow with hidden-window count. Each pane runs a lightweight
input reader for terminal paste; the single daemon scans the global inventory
and sends frames only to panes visible in attached clients. With every client
detached, one active pane stays warm for the next attach.

## Multiplexer backends

The scan, sidebar, daemon, overlays, snapshot and live settings reach the
server only through the `Multiplexer` trait in `src/mux.rs`. tmux
(`src/mux/tmux.rs`, with its control-mode client in `src/mux/tmux/control.rs`)
and Rex (`src/mux/rex.rs`, with the Lua scripts it runs in `src/mux/rex/`)
implement it; `mux::backend()` picks one per process. A backend answers
questions and performs primitive actions; deciding what to scan, when to
rescan, widths, ownership and undo stays in shared code.

Rex differs where its server does: it routes no keys, so each sidebar block's
reader forwards its terminal input (`mux::routes_keys`); it sizes splits by
ratio, so `rex/place.lua` places sidebars and settles their widths, and its
panes report `SidebarPane::self_sized`; it renumbers windows after a close,
so restore matches them by id (`Live::by_id`). The Lua policy has its own test,
`tests/rex/layout.lua`, which `tests/run.sh` runs.

To add a backend:

- Implement every required trait method, so a missing feature fails to
  compile instead of silently doing nothing. Ids are opaque strings; only the
  backend that issued one reads meaning into it.
- The defaulted methods (`key_sink`, `input_mode`, `install_keys`, `settle`,
  `dock`, `inherit_header`, `notice`) serve servers that route keys or carry
  a theme themselves; their no-op defaults suit one that forwards terminal
  input.
- Answer the connectionless functions next to the trait (`runtime_dir`,
  `own_pane`, `options`, `publish_reload`, `owner`, `run_command`,
  `reinstall_keys`, `close_view`, `notification_server`, `open_notified`) for
  commands that hold no connection.
- Test only the translation: commands built, replies parsed. Shared behaviour
  is tested once against the in-memory backend in `src/mux/fake.rs`.

Everything tmux runs from its bindings and hooks lives in the tmux adapter:
key tables and hooks (`src/mux/tmux/setup.rs`), sidebar panes
(`panes.rs`), the toggle (`toggle.rs`), key, click and wheel senders
(`keys.rs`), update teardown and reopen (`view.rs`) and notification clicks
(`notified.rs`). `main.rs` hands every internal command it does not own to
`mux::run_command`. Code outside the `mux` module never names `mux::tmux` or
`mux::rex`: `tests/sh/mux-boundary.sh` enforces that,
`tests/sh/mux-boundary-self-test.sh` proves the gate catches a planted import,
and `tests/run.sh` pins `AGENMUX_MUX=tmux` so the suites run against tmux even
from a Rex block.
