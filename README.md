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
| `t` | topics board (see below) |
| `R` | open the root chat |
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

More keys (all optional):

```toml
handoff_terminal = "warp"            # where topics, handoffs and the root chat open
topics_home      = "~/aescape/topics" # non-repo topics live in <home>/<slug>/, the root chat in <home>/_root/
summary_model    = "haiku"           # model for the background summaries
branch_prefix    = "om"              # new worktrees: .claude/worktrees/om-<KEY>, branch om/<KEY>
```

## Topics

A *topic* is a thread of work, usually a Jira key (`PLAT-2429`). ccx derives topics from your sessions —
the worktree/branch name, the branch recorded in the session, then the session title and first prompt — so
one topic can span several repos and sessions. A worktree with no ticket is its own topic; sessions from the
last 14 days that match nothing show up as `s-<id>` topics (`ccx topic adopt` moves them). Sessions run from
`<topics_home>/<slug>/` belong to topic `<slug>`, which is where work that has no repo goes
(`ccx topic new <slug> "<title>" --dir`).

What you record about a topic (status, next step, summaries, resolution note) is stored in
`~/.ccx/topics/<key>.json`, outside any worktree, so it survives the worktree being deleted.

TUI (`t`): `enter` open (resumes the latest session in Warp), `/` filter, `s` cycle status, `u` regenerate
"where I left off", `x` mark done and write the resolution note, `a` show done, `c` copy command.

```
ccx topics [--all] [--json]       the board, most urgent first
ccx topics refresh [--all]        write "where I left off" for open topics that lack a current one
ccx topic show|set|note|done|left-off|new|adopt ...
ccx search <words...>             topic cards, resolution notes and every transcript (all words must match)
ccx handoff <target>              open a worktree/topic in a new Warp tab; you type the first message
```

Statuses: `waiting-on-me`, `active`, `waiting-on-others`, `parked`, `done`.

## Root chat

`ccx root` (or `R` in the TUI) opens a read-only Claude session in `<topics_home>/_root`. It continues the
previous root conversation (`ccx root --new` starts over). It knows the commands above, can run the
`aescape-rca:rca` skill, and answers "what's open?" / "have we seen this before?" from the board and your
transcripts. For work that needs edits it hands off, and nothing is typed into the new session for you:

```
ccx handoff topic:PLAT-2429
ccx handoff om-PLAT-2389 --fresh                    # an existing worktree, new session
ccx handoff new:robot-stack:PLAT-2500 --dry-run     # create a worktree (shows free disk first)
ccx handoff topic:PLAT-2429 --prompt "..."          # optional: seed a first message (the root chat never does)
```

Existing topics/worktrees resume their latest session by default (`--fresh` for a new one). The handoff opens
a Warp tab: ccx writes a Warp launch configuration that runs `ccx --run-handoff`, which `exec`s `claude` with
an optional first prompt (no shell quoting involved). `--here` runs it in the current terminal instead.
