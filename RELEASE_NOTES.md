# agenmux v0.9.3

## What's changed

- Fixed tmux sidebar navigation after dragging the pane border or resizing with inherited key bindings. `j` and `k` keep moving the selection when the sidebar stays focused. [#270](https://github.com/snirt/agenmux/pull/270)
- Set `display.animate_text = false` to turn off the working-row highlight and finished-row pulse without disabling the spinner or status blinking. [#272](https://github.com/snirt/agenmux/pull/272)

### Upgrading from agents-mon

The `agents-mon.tmux` entry point will be removed in **v1.0.0**. Before
upgrading, change `agents-mon.tmux` to `agenmux.tmux` in your tmux
`run-shell` line. Keep the directory path as it is. Both filenames work
throughout the 0.x series.

### Assets

- Linux x86_64
- Linux aarch64
- macOS x86_64
- macOS aarch64
- SHA-256 checksums
