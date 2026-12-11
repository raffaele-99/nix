# rai keybindings

`C-` = Ctrl, `A-` = Alt, `S-` = Shift, `CR` = Enter.

## Global / prompt modes

| Key | Action |
|---|---|
| `Ctrl+C` | Abort the current generation |
| `Ctrl+O` | Toggle expanded tool output |
| `Ctrl+T` | Show/hide thinking blocks |
| `Ctrl+X` | Yank the last message |
| `Ctrl+B` | Cycle sandbox |
| `Shift+Tab` | Cycle thinking level |
| `Ctrl+L` | Open model picker |
| `Ctrl+G` | Open parent conversation |
| `Alt+Up` | Dequeue/restore a queued message |

## Insert / command entry

| Key | Action |
|---|---|
| `Enter` | Submit as steering |
| `Alt+Enter` | Submit as a follow-up |
| `Shift+Enter` or `Ctrl+J` | Insert a newline |
| `Tab` | Path completion |
| `Esc` | Switch to Normal mode |

In the slash-command menu: `Up`/`Down` or `Ctrl+P`/`Ctrl+N` to move, `Tab` to complete, `Enter` to run, `Esc` to dismiss.

## Normal mode

`Enter` submits, `Alt+Enter` submits a follow-up, and **space space** opens the conversation graph.

Normal mode is vi-style:

- Motions: `h j k l`, `w W b B e E`, `0 ^ $`, `f F t T`, `; ,`, `%`, `gg`, `G`, `_`
- Operators: `d`, `c`, `y`, `gu`, `gU`, `g~`
- Text objects: `iw`/`aw`, `i"`/`a"`, `i(`/`a(`, etc.
- Commands: `x X D C s S Y p P u`, `i a I A o O`, `J`, `~`, `r`, `.`, `v`, `V`
- `u` undoes, `Ctrl+R` redoes, `Backspace` acts like `h`

## Graph mode

| Key | Action |
|---|---|
| `Left` / `Right` | Previous / next node |
| `0` / `^` / `$` | First / last sibling node |
| `Down` / `Up` | Child / parent |
| `gg` / `G` | Top / bottom |
| `Enter` | Open selected node |
| `Ctrl+N` / `Ctrl+P` | Next / previous generation |
| `/` | Search |
| `n` / `N` | Next / previous search match |
| `Ctrl+O` | Toggle detail |
| `q` or `Esc` | Close graph |

## Model / endpoint pickers

`Up`/`Down` or `Ctrl+P`/`Ctrl+N` to move, `Enter` to select, `Esc` to cancel.
