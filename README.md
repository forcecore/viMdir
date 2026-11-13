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
| F10 | MCD directory tree |
| F11 | Change directory by path |
| Alt+Left / Alt+Right | Directory history |
| Type a filename, Ctrl+L | Prefix search, next match |
| Space | Mark/unmark and advance |
| Alt+U / Ctrl+A, `*` | Select all/clear, invert |
| `+` / `-` | Select/deselect by wildcard |
| Alt+C / Insert | Copy |
| Alt+M / F6 | Move |
| Alt+R / F2 | Rename current entry |
| F7 | Create directory |
| Alt+D / F8 / Delete | Move to trash, with Yes/Cancel confirmation |
| Shift+Delete | Permanently delete, with separate confirmation |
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

## MCD directory tree

Press **F10** to open the tree with the current directory selected. Its ancestors
and immediate children are expanded. Enter chooses the highlighted directory;
Esc cancels without changing the browser directory. The chosen directory also
becomes your shell directory when you exit through the shell function.

- Up/Down, Home/End, PgUp/PgDn move through visible directories.
- Right or `+` expands a branch; Right again moves into its first child.
- Left collapses an open branch, or moves to its parent if closed. `-` collapses;
  `.` moves directly to the parent. Backspace edits search, or moves to parent.
- Type a name to search expanded branches; Ctrl+L or Space finds the next match.
- F2 or F5 rereads the selected branch (discarding its expanded descendants).

Branches load on demand, with dot-directories included. Directory symlinks are
excluded to prevent loops. The tree is rebuilt around the current directory on
each opening; it does not scan the entire disk or maintain an on-disk index.
A limit of 50,000 visible directories produces an explicit error if reached.
Unreadable or vanished branches show an error inside MCD and keep the tree open.

## File operations

Operations apply to marked entries, or the current entry if nothing is marked.
Rename always applies to the current entry. Copy/move accept an existing target
directory, or a new filename for a single entry.

In the copy/move destination field, type a path or press **F10** to browse with
MCD. The tree starts at the typed directory, or its nearest existing parent if
the full path does not exist. Relative paths and `~/` use the same rules as the
text field. Enter in the tree returns the chosen directory to the field, with a
trailing slash so you can append a filename. You can edit the result before
pressing Enter in the field to execute the operation. Esc in the tree returns
to the unchanged field; another Esc cancels the copy/move. The source directory,
marked files, and pending operation are preserved while picking a destination.
This flow has exactly two dialog levels; F10 in the main browser still navigates.

Existing targets are refused, including dangling symlinks. Directory copies preserve symlinks without following
them. Moves use Linux's atomic no-replace rename; across filesystems, use copy,
verify, then remove the source. Delete/F8/Alt+D move entries to the desktop trash
using the `gio trash` executable. GIO must be installed at runtime and on `PATH`;
no GTK/GIO library or extra dependency is needed to build MDIR. There is no shell
involved in trashing, and filenames are passed as separate arguments.

Shift+Delete permanently removes entries and explicitly labels its confirmation.
Both confirmations list affected entries and default to Cancel. Press Y (or use
arrows/Tab) to select **Yes**, then Enter to confirm. Esc cancels; Enter on the
default Cancel leaves files untouched.
Removing a directory includes all of its contents. Trashed items can be recovered
through the desktop trash or GIO's restore command; MDIR does not yet include a
trash browser. `gio trash --list` lists trash entries.

If GIO is missing or a filesystem refuses trashing, MDIR shows the error and
stops the batch. It never falls back to permanent deletion. Earlier entries in
the batch may already have been trashed; those remain recoverable.

Operations run in the foreground. An error can leave partial work; the error
message and operation log identify paths. No automatic retries or rollback.
Permissions are preserved by copy, but ownership, hard-link relationships,
filesystem attributes, and modification times are not preserved.

The viewer reads at most 2 MiB, replaces invalid UTF-8, and strips control
characters. It is a text preview, not a binary or legacy Korean encoding viewer.
F4 uses `$EDITOR` as an executable path (no embedded arguments), defaulting to
`vi`. Shell commands run under `$SHELL -c` (Bash, Zsh, or a POSIX shell) in the displayed
directory; press Enter after they finish to return. Their final working directory
is passed back to MDIR, so `cd /`, `cd ..`, `cd "a directory"`, `cd`, and `cd -`
update the browser and the directory returned to your shell on exit. Compound
commands also report their final directory, including when the last command fails.
A subshell such as `(cd /)` does not change the command shell's directory.
`exec` replaces the command shell and bypasses its directory handoff. Executables are not launched by Enter: use
the shell-command dialog when you want to run one.

Each session prints its log filename (`$TMPDIR/mdir-*.log`, usually `/tmp`).
The log records directory reads and file-operation paths, not file contents.
These logs remain until you remove them or your temporary directory is cleaned.

`[MDIR-1]` means a requested operation failed. Read the dialog and log for the
source/destination paths, inspect for partial copies, and fix the named cause
(e.g. permissions or an existing target) before trying again. Nothing retries
or deletes a partial destination automatically.

`[MDIR-2]` means an MCD branch could not be opened or refreshed. Check the named
path and its permissions, or collapse branches if the visible-node limit was
reached. Select another branch or press Esc to return.

`[MDIR-3]` means GIO could not trash an entry or its result could not be verified.
Check whether `gio` is installed and inspect the reported error and source path.
Fix the cause before retrying, or choose Shift+Delete deliberately if permanent
removal is desired. No permanent removal is attempted by the trash operation.

This version implements local browsing, MCD, and file management. Archive
browsing, FTP/SFTP, DOS execution, configurable program keys, and persistent
settings are not implemented.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
```

The shell-directory regression test drives the real executable and shell wrapper
through a pseudo-terminal under Bash, Zsh, and `/bin/sh`. It checks both the next
command's working directory and the parent shell's directory after quitting,
including failed `cd` and subshell negative controls. These shells must be
installed to run it. Deletion tests cover current and marked files through Delete,
F8, Alt+D, and permanent Shift+Delete, with default-Cancel and Esc negative
controls and an untouched unselected file. Trash tests isolate `XDG_DATA_HOME`,
verify payloads and original-path metadata, and inject missing/failing GIO to
verify sources survive without permanent fallback. Directory/symlink tests check
that contents survive and link targets remain untouched. Fixtures are disposable
and removed afterward. Destination-picker tests cover typed paths, nested MCD
selection, nearest existing parents, cancellation, editing the chosen path, and
preserving the source directory and marked set for copy/move.

The new Rust code is MIT licensed. The supplied MDIR binaries/documentation and
LinM retain their own licenses; this project's license does not relicense them.
