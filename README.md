# mdir · Rust edition

A Linux terminal file manager inspired by MDIR III: a blue screen, one directory
spread across columns, type-to-find, and Alt-key file commands. Written from
scratch in Rust; `dos/` and `linm/` are references, not build dependencies.

## Run — and return your shell to the directory you browsed

```sh
cargo build --release
export MDIR_BIN="$PWD/target/release/mdir"
source "$PWD/shell/mdir.sh"
mdir
```

Browse into a directory and press **Alt+X** or **Ctrl+Q**. Your shell changes to
that directory. The Bash/Zsh function uses a private temporary file containing
the final path, terminated with NUL; spaces, Unicode, and newlines are supported.
The file is removed afterward. A failed launch leaves your shell directory alone.

For a permanent setup:

```sh
cargo install --path . --locked
```

Add `source /absolute/path/to/this/repo/shell/mdir.sh` to `~/.bashrc` or `~/.zshrc`.
Ensure Cargo's binary directory is on `PATH`. Unset `MDIR_BIN` if you previously
pointed it at a development binary. The shell function must be sourced: executing
it as a child script cannot change the invoking shell's directory.

The executable also works directly as `mdir [DIRECTORY]`, but only the shell
function can change the parent shell's directory. `mdir --help` lists CLI options.

## Keys

| Key | Action |
| --- | --- |
| Arrows, PgUp/PgDn, Home/End | Navigate entries and columns |
| Enter / Tab | Enter directory or view file |
| `.` / Backspace | Parent directory (Backspace edits active search) |
| `\`, `~` | Root, home |
| F10 / F11 | Change directory by path |
| Alt+Left / Alt+Right | Directory history |
| Type a filename, Ctrl+L | Prefix search, next match |
| Space | Mark/unmark and advance |
| Alt+U / Ctrl+A, `*` | Select all/clear, invert |
| `+` / `-` | Select/deselect by wildcard |
| Alt+C / Insert | Copy |
| Alt+M / F6 | Move |
| Alt+R / F2 | Rename current entry |
| F7 | Create directory |
| Alt+D / F8 / Delete | Permanent delete, with typed confirmation |
| Alt+V / F3, F4, F9 | Viewer, external editor, information |
| Alt+1 through Alt+6 | Column count (adapted to terminal width) |
| Alt+N / E / S / T | Sort by name / extension / size / modified |
| Alt+- | Reverse sort |
| Alt+Z, F5 / Ctrl+R | Hidden files, refresh |
| `/` or `?` | Shell command in the displayed directory |
| F1, F12 | Help, command menu |
| Esc | Close dialog or clear search and selection |
| Alt+X / Ctrl+Q | Exit to shell |

In input dialogs, Ctrl+U clears the field, Backspace edits, Enter accepts, and
Esc cancels. Paths support `~` and `~/`. They are literal paths, not shell code.
Some terminals intercept Alt shortcuts; function keys provide alternatives.

## File operations

Operations apply to marked entries, or the current entry if nothing is marked.
Rename always applies to the current entry. Copy/move accept an existing target
directory, or a new filename for a single entry. Existing targets are refused,
including dangling symlinks. Directory copies preserve symlinks without following
them. Moves use Linux's atomic no-replace rename; across filesystems, use copy,
verify, then delete. Delete is permanent and requires typing `DELETE`.

Operations run in the foreground. An error can leave partial work; the error
message and operation log identify paths. No automatic retries or rollback.
Permissions are preserved by copy, but ownership, hard-link relationships,
filesystem attributes, and modification times are not preserved.

The viewer reads at most 2 MiB, replaces invalid UTF-8, and strips control
characters. It is a text preview, not a binary or legacy Korean encoding viewer.
F4 uses `$EDITOR` as an executable path (no embedded arguments), defaulting to
`vi`. External commands run under `$SHELL -c` in the displayed directory; press
Enter after they finish to return. Executables are not launched by Enter: use
the shell-command dialog when you want to run one.

Each session prints its log filename (`$TMPDIR/mdir-*.log`, usually `/tmp`).
The log records directory reads and file-operation paths, not file contents.
These logs remain until you remove them or your temporary directory is cleaned.

`[MDIR-1]` means a requested operation failed. Read the dialog and log for the
source/destination paths, inspect for partial copies, and fix the named cause
(e.g. permissions or an existing target) before trying again. Nothing retries
or deletes a partial destination automatically.

This initial version implements local browsing and file management. Archive
browsing, FTP/SFTP, an MCD directory tree, DOS execution, configurable program
keys, and persistent settings are not implemented. F10 opens path navigation.

## Development

```sh
cargo fmt --check
cargo clippy --locked -- -D warnings
cargo build --locked
```

There is no automated test suite yet. Verification uses the real executable in a
pseudo-terminal and disposable files, including Bash/Zsh cwd handoff and
filesystem checks independent of the UI.

The new Rust code is MIT licensed. The supplied MDIR binaries/documentation and
LinM retain their own licenses; this project's license does not relicense them.
