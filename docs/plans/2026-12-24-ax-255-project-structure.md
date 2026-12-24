# AX-255: project structure

Continue from the multiplexer routing merged in #259. Keep the plugin entry
points, CLI, persisted formats and tmux/Rex behavior stable. The release
picker and update notice should agree with the updater on valid, newer tags.

1. Reproduce the release cache discrepancies. Let `release` read and
   interpret both generations of cache files. Keep presentation in the UI.
2. Separate terminal handling, key decoding and FIFO writes. Leave command
   definitions and mutation outcomes to #81. Use `foo.rs` with `foo/` for
   modules with children and keep the multiplexer check effective.
3. Give selection its own state and test it with pane inventories. Keep
   filtering, viewport geometry, snapshot storage and server calls outside it.
4. Centralize setting definitions and the edit transaction in `app_config`.
   Verify the effective report, help, editor and error recovery together.
5. Isolate animation scheduling and effects. Drive tests with explicit
   timestamps and retain real frame, patch and click-map coverage.
6. Group the shell, Rex and agent fixtures, update every active reference,
   archive completed plans, and document the two container workflows and
   the lifecycle of the legacy entry point. Check for stray tmux sockets.

Run targeted checks after each change, then `cargo fmt --check`,
`cargo test --locked` and `tests/run.sh`. Smoke-test navigation and an agent
transition in isolated tmux and Rex sessions. Review the diff and fixture
contents before delivery.
