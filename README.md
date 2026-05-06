# ccx

A terminal UI for browsing Claude Code sessions and the git worktrees they live in.

`ccx` scans `~/.claude/projects/` for session transcripts and your configured repo roots for worktrees, joins them by `cwd`, and lets you resume a session in VS Code or copy a `claude --resume` command for any terminal.

## Build

```
cargo build --release
```

The binary lands at `target/release/ccx`. Drop it on your `PATH`.

## Usage

```
ccx                launch the TUI
ccx --sessions     dump scanned sessions to stdout
ccx --worktrees    dump discovered worktrees to stdout
ccx --join         dump worktrees with their sessions
ccx --help
```

### Key bindings (TUI)

| Key | Action |
| --- | --- |
| `j`/`k`, `↓`/`↑` | move selection |
| `Tab`, `h`/`l`, `←`/`→` | switch pane (worktrees ↔ sessions) |
| `Enter` | resume selected session |
| `v` | open worktree in VS Code (writes a `.vscode/tasks.json` that runs `claude --resume` in the integrated terminal) |
| `c` | copy `cd <worktree> && claude --resume <id>` to the clipboard |
| `d` | delete selected session (move to trash) |
| `b` | open Chrome bookmarks picker |
| `r` | refresh |
| `q`, `Esc` | quit |

## Config

`~/.config/ccx/config.toml`:

```toml
repo_roots = ["~/code", "~/work"]
terminal = "clipboard"   # or: gnome-terminal, kitty, alacritty, wezterm, foot
```

Defaults: `repo_roots = ["~/aescape"]`, `terminal = "clipboard"`.
