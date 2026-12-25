# Contributing

Thanks for helping out. This is a small Rust plugin with minimal pre-binary
shell bootstrap — keep changes in that spirit.

## Setup

```sh
git clone https://github.com/snirt/agenmux
cd agenmux
cargo test --locked
tests/run.sh          # private-tmux and integration checks
make container-test   # release/install smoke with tmux 3.7b (network required)
```

Use Rust 1.90 or newer. The integration checks need Bash, tmux, Expect and
Lua. The container smoke test also needs Docker or Podman.

## Adding an agent

Most contributions are new agents — and most need **no code**, just a `.conf`.
See [Adding / overriding agents](docs/custom-agents.md) for the
config format.

1. Add `agents/<name>.conf`.
2. Capture the title and screen in a private temporary directory as the
   agent moves from idle to working and back. For example:

   ```sh
   capture=$(mktemp -d)
   tmux capture-pane -p -t "$pane" > "$capture/working.txt"
   tmux display-message -p -t "$pane" '#{pane_title}' > "$capture/working.title"
   ```

   Replace prompts, local paths and identifying details with placeholders.
   Keep only the UI structure needed for detection. Save the reviewed files
   under `tests/fixtures/<name>/`, using `idle.txt`, `working.txt`,
   `working-2.txt`, `blocked.txt` and matching `.title` files as needed.
3. Run `cargo test --locked --test parity` and `tests/run.sh`. The parity
   test discovers the screens and derives the expected state from each filename.

## Code changes

- Rust is the sole runtime. Keep bootstrap and packaging shell small and avoid
  new runtime dependencies.
- Detection lives in `src/detect.rs`; `agenmux list`/`status` TSV and status
  output are contracts consumed by the sidebar and tmux status segment.
- Runtime tmux integration lives in `src/mux/tmux/` (`setup.rs`, `panes.rs`,
  `toggle.rs`, `keys.rs`); preserve option names, hook indexes,
  processless panes, and exact-client targeting. Rex integration lives in
  `src/mux/rex.rs`, the Lua scripts in `src/mux/rex/`, and `rex/agenmux.lua`.
  Code outside the `mux` module never names either backend: it uses the
  `Multiplexer` trait or the connection-less functions in `src/mux.rs`;
  see [Multiplexer backends](docs/development.md#multiplexer-backends).
- The only shell boundary is `agenmux.tmux`, `scripts/install-bin.sh`,
  `scripts/install-app.sh`, and `scripts/version.sh`; Rex's boundary is
  `rex/agenmux.lua`. Do not put runtime logic back into shell wrappers.
- Match existing Rust and shell style, quote shell expansions, and prefer tmux
  format strings over extra subprocesses on hot paths.
- Keep implementation plans in `docs/plans/YYYY-MM-DD-ax-NNN-slug.md`.
  Use the issue number, padded to at least three digits. Move finished
  plans to `docs/plans/archive/`. In the archive, `ax-000` identifies
  historical work with no known issue.

## Before you open a PR

- [ ] `cargo test --locked` passes
- [ ] `tests/run.sh` passes (includes `tests/sh/no-stale-runtime-refs.sh`)
- [ ] New/changed detection has a fixture behind it
- [ ] README or `docs/` updated if you added an option or changed behavior
- [ ] One focused change per PR

## Releasing

`Cargo.toml` is the only source of truth for the project version. Update
`RELEASE_NOTES.md` first, then prepare a patch or minor release:

```sh
make patch-bump          # 0.6.1 -> 0.6.2; make bump is an alias
make minor-bump          # 0.6.1 -> 0.7.0 instead, resetting patch to zero
git diff                 # review notes, Cargo.toml, and Cargo.lock
```

Preparation checks that notes changed since the previous release, updates
the manifest and generated lockfile, then runs `cargo test --locked` and
`tests/run.sh`. If a suite fails, fix it and rerun the suites before opening a
PR; version files remain edited for review. The command creates no commit or
tag. Commit the three files and open a PR. CI checks release readiness on
version-changing PRs and again on untagged `master` or a manually pushed release
tag, before builds.
Ordinary PRs do not need new release notes. Once the checks and platform builds
pass on `master`, CI tags that commit and publishes the release from the same
run. A `master` push whose version is already tagged does nothing.

`make release` is a guarded manual alternative when CI publication is unavailable
**before** preparing a version PR. Start with a clean worktree:

```sh
git switch master
git pull --ff-only
# Edit RELEASE_NOTES.md for the new release.
make patch-bump                  # or make minor-bump; runs both test suites
git diff                         # review notes and Cargo files
git add RELEASE_NOTES.md Cargo.toml Cargo.lock
git commit -m "chore: bump version to $(bash scripts/version.sh)"
git tag "$(bash scripts/version.sh tag)"
make release                     # atomically pushes master and the tag
```

It requires exactly one local bump commit ahead of `origin/master` with that
commit message and tag at `HEAD`. It cannot retry publication after a version
PR has already merged. CI rejects a manually pushed tag that does not match
the manifest.

## Reporting bugs

For a detection bug, include the agent, the expected state and a sanitized
example of the misdetected screen and title. Follow the [capture
steps](#adding-an-agent) before sharing anything from a live pane.
