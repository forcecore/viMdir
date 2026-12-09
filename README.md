# vimdir

English · [한국어](README.ko.md) · [Quick start](INSTALL.md)

A simple Linux terminal file manager for anyone who misses MDIR III. Vimdir
brings MDIR-style browsing and Vim keys together in an application written in Rust.

![Vimdir screenshot](imgs/vimdir.png)

## Why Vimdir?

- **Simple to install.** Use the `vimdir` binary and source `vimdir.sh` in Bash
  or Zsh. The shell script lets you exit directly into the directory you browsed.
- **Vim keys.** Move with `hjkl`, jump with `gg` and `G`, search with `/`, and
  select a range with `v`.
  `m` to bookmark directories!
- **Easy to pick up.** Coming from `vifm` or another terminal file manager?
  The screen shows common shortcuts, and F12 lists the available commands and
  their keys for the active pane. Highlight a command and press Enter to run it.
- **One directory at a time.** Simple approached used by Dolphin and Thunar.
  We don't need Midnight Commander's dual panes all the time!
- **SFTP and rsync.** Browse and transfer files over SFTP, and preview or run
  rsync synchronization between local and remote directories.

## Install a release

### Debian or Ubuntu package

Install the `.deb` for your architecture system-wide with APT. Replace the
example filename with the one you downloaded or built.

```sh
sudo apt install ./vimdir_VERSION_ARCH.deb
```

### Arch Linux package

With `base-devel` installed, run these commands from the source checkout:

```sh
cd packaging/aur
makepkg -si
```

### Shell integration for packaged installs

Add this line to `~/.bashrc` or `~/.zshrc`, then open a new shell:

```sh
source /usr/share/vimdir/vimdir.sh
```

These packages install the executable at `/usr/bin/vimdir`, the example config at
`/usr/share/vimdir/config.example.yaml`, and the docs under `/usr/share/doc/vimdir/`.

### Linux tarball

The Linux archive for your platform extracts into a single folder named after
the archive, without `.tar.gz`. To install its contents into `~/.local`, strip
that outer folder during extraction.

```sh
mkdir -p "$HOME/.local"
tar -xzf /path/to/vimdir-RELEASE.tar.gz --strip-components=1 -C "$HOME/.local"
```

Add these lines to `~/.bashrc` or `~/.zshrc`, then open a new shell:

```sh
export PATH="$HOME/.local/bin:$PATH"
source "$HOME/.local/share/vimdir/vimdir.sh"
```

The English and Korean READMEs and installation guides, license, and
`config.example.yaml` are in `~/.local/share/vimdir/`.
To customize the viewer configuration, copy the example to
`${XDG_CONFIG_HOME:-$HOME/.config}/vimdir/config.yaml` and edit it.
See the external programs below for optional features.

### Example: install under `~/opt/vimdir`

Extract the archive contents into the custom prefix.

```sh
mkdir -p "$HOME/opt/vimdir"
tar -xzf /path/to/vimdir-RELEASE.tar.gz --strip-components=1 -C "$HOME/opt/vimdir"
```

Add these lines to `~/.bashrc` or `~/.zshrc` for this install:

```sh
export PATH="$HOME/opt/vimdir/bin:$PATH"
source "$HOME/opt/vimdir/share/vimdir/vimdir.sh"
```

### Build a release archive

To build a release archive from the source checkout, run `./scripts/release.sh`.
It builds for the current Linux Rust host and writes the archive to `target/dist/`.
Pass an output directory to write elsewhere. Releases use the local date
(`YYYY.mm.dd`). For the same target and output directory, additional releases
on that date append `-rev2`, `-rev3`, and so on to the version. Keep earlier
archives in that directory so the script can pick the next available revision.

### Build a Debian package

Run `./scripts/release-deb.sh` on a GNU/Linux Rust host with `dpkg-deb`,
`dpkg-architecture` (from `dpkg-dev` on Debian or Ubuntu), and `readelf` (from
`binutils`). The script builds a locked release and writes
`target/dist/vimdir_<YYYY.mm.dd>-<revision>_<architecture>.deb`. Pass an output
directory to write elsewhere. Keep earlier packages there to advance the
revision. For distribution, build on the oldest Debian or Ubuntu release you
intend to support so the binary can use that release's glibc.

## Run from source — and return your shell to the directory you browsed

```sh
cargo build --release --locked
export VIMDIR_BIN="$PWD/target/release/vimdir"
source "$PWD/shell/vimdir.sh"
vimdir
```

Browse into a local directory and press **q**, **Alt+X**, or **Ctrl+Q**. Your shell changes to
that directory. While connected to SFTP, **q** or **:q** asks to close the remote
connection and return to local browsing; **Ctrl+Q / Alt+X** exits vimdir entirely.
The Bash/Zsh function uses a private temporary file containing
the final path, terminated with NUL; spaces, Unicode, and newlines are supported.
The file is removed afterward. A failed launch leaves your shell directory alone.

**Ctrl+Z** suspends vimdir and restores the shell terminal. Run **`fg`** to resume
with the same cursor, marked files, and open dialog. This works from every vimdir
mode, including while a directory is loading. Normal shell job control is required.
After resuming and quitting, the shell still changes to the browsed directory.
The interactive wrapper installs a prompt hook (preserving existing hooks) to
complete the directory handoff when a suspended job later exits. If upgrading,
rebuild or reinstall the binary you launch, then source `shell/vimdir.sh` again.
The wrapper and binary share the private temporary-directory setup; restarting
vimdir alone does not reload a shell function that was sourced earlier.

For a permanent setup:

```sh
cargo install --path . --locked
```

Add `source /absolute/path/to/this/repo/shell/vimdir.sh` to `~/.bashrc` or `~/.zshrc`.
Ensure Cargo's binary directory is on `PATH`. Unset `VIMDIR_BIN` if you previously
pointed it at a development binary. The shell function must be sourced: executing
it as a child script cannot change the invoking shell's directory.

The executable also works directly as `vimdir [DIRECTORY]`, but only the shell
function can change the parent shell's directory. `vimdir --help` lists CLI options.

Navigation preserves logical paths, like Bash/Zsh `cd -L`. Entering
`~/systemctl` when it links to `~/.config/systemd/user` keeps `~/systemctl` as
the browsed path; Backspace, the `..` entry, and `:cd ..` return to `~`.
History, F9 destinations, shell commands, and the shell directory handoff retain
that path too. Starting vimdir inside a symlink directory uses the shell's `PWD`
when it resolves to the actual working directory. Canonical paths are still
used for copy/move safety checks.

If upgrading from the old `mdir` name, update your shell startup file to source
`shell/vimdir.sh`, and replace `MDIR_BIN` with `VIMDIR_BIN` if you use that override.
Start a new shell or run `unset -f mdir` to remove the old shell function.

## External programs

The Rust build uses a Rust YAML parser and needs no GIO, pager, or archive system libraries. These programs
are invoked at runtime for the corresponding actions:

| Action | Required executable |
| --- | --- |
| F3 / Enter / Alt+V / menu View | Configured extension viewer; otherwise `$PAGER`, or `less` when unset |
| F1 / menu Help | `$PAGER`, or `less` when unset |
| F4 edit | `$EDITOR`, or `vi` when unset |
| F9 Info | Optional `file`; for SSH files, `file` and shell access on the server |
| Trash | `gio`, as described below |
| `x` Extract here | `ark` (Qt/KDE runtime dependencies; no Rust bindings) |
| `C` Compress | `ark`, with support for the selected archive format |
| `s` SFTP | `ssh` locally and an SSH server with SFTP on the remote host |
| `c` in SFTP mode | OpenSSH 9.0 or later for local `scp` in SFTP mode |
| Remote F3 / Enter preview | `gzip` locally and remotely, remote shell access over SSH, and the usual viewer/pager locally |
| `R` / `:rsync` directory sync | `rsync` locally and remotely, plus remote shell access over SSH |
| Shell commands | `$SHELL`, or `/bin/sh` when unset |

Install `less` (typically the `less` package) for default file viewing, or install
and configure another pager. A missing pager produces an error and returns you
to vimdir; vimdir does not silently choose another viewer.

```sh
export PAGER='less -R'
```

`PAGER` accepts a program followed by arguments, with shell-style quoting and
escaping. For example, `PAGER='"/path/with spaces/pager" --option'` is supported.
It is parsed as arguments, not executed as shell code: pipes, redirects,
variables, and command substitutions are not evaluated. Use an executable wrapper
script for a more elaborate setup. An empty or malformed `PAGER` is an error.
The selected file's absolute path is appended as one argument.
For help, the appended path refers to a temporary copy of the embedded help.

For archive listings and compressed or converted previews, optionally install
and configure [lesspipe](https://lesspipe.org/docs.html) for `less`. Its helper
programs depend on the formats you want to view. Vimdir inherits `LESSOPEN`,
`LESSCLOSE`, and `LESS` unchanged; it does not install or configure preprocessors.
Archive browsing and extraction are not added by this integration.

When the pager executable is named `less`, vimdir shows these cues before launch:
`q` returns to vimdir; at the initial binary-file question, type `y` then Enter
to view, or press Enter alone (default **No**) to cancel. `n` then Enter also
cancels. Vimdir keeps less's own confirmation and does not force binary files open.
For file viewing, less returns status 1 both when a binary file is declined and
for some read errors. Vimdir reports this in its status bar instead of opening a
failure dialog; it does not assume which happened. Missing executables and other
failure statuses still show an error dialog.

## Viewers by extension

Create `~/.config/vimdir/config.yaml` to associate filename extensions with viewer
commands. If `XDG_CONFIG_HOME` is set, vimdir uses
`$XDG_CONFIG_HOME/vimdir/config.yaml` instead. The configuration directory must be
absolute. A missing file means all files use the existing `$PAGER`/`less` behavior.

```yaml
viewers:
  pdf:
    command: ["zathura", "$path"]
  md:
    command: ["less", "-R", "$path"]
  tar.gz:
    command: ["/absolute/path/to/your-archive-viewer", "$path"]
```

[config.example.yaml](config.example.yaml) is a commented starting point. Choose
programs installed on your system; vimdir neither installs them nor creates your
personal configuration automatically.

- Matching uses filename extensions only, case-insensitively. `pdf`, `.PDF`, and
  `Pdf` mean the same extension; defining more than one is an error.
- Compound extensions are supported: `tar.gz` wins over `gz`. There are no MIME
  checks or wildcards. A dotfile such as `.pdf` alone has no extension.
- `command` is a YAML list containing the executable and its arguments. Include
  `$path` as a **separate argument**, anywhere after the executable. It becomes
  the original absolute file path, preserving spaces, Unicode, and filename bytes.
  Do not use embedded forms such as `--file=$path`; use `--file`, `$path` instead.
- No shell is invoked automatically. Other `$variables`, `~`, pipes, redirects, and substitutions
  are not expanded. Use an absolute executable path or a program found on `PATH`.
  An argument containing spaces is one YAML string, not a shell-quoted command.
  To use a pipeline, explicitly invoke a shell, as in the example below.
- F3, Enter on a file, Alt+V, and menu View share these associations. F4 still
  uses `$EDITOR`. Unmatched files use `$PAGER`; a missing or failing associated
  viewer reports its result and never silently falls back to another program.
- Viewers inherit the browsed directory and terminal. Vimdir returns when the
  command exits, preserving cursor and marks. Programs that detach control their
  own window lifetime; use their wait/foreground option if desired.

Configuration is validated once at startup and stays fixed for the session;
restart vimdir after changes. Unknown fields, duplicate extensions, malformed
YAML, empty commands, and commands without `$path` are errors naming the config
file. Viewer program availability is checked when invoked, so associations can
remain configured on machines without every viewer installed.

For example, decompress a `.log.gz` file into `less`:

```yaml
viewers:
  log.gz:
    command: ["sh", "-c", 'zcat -- "$1" | less', "vimdir-viewer", "$path"]
```

`vimdir-viewer` is an arbitrary label supplying the shell's `$0`, not a vimdir
macro or executable. Vimdir replaces the separate `$path` argument with the file
path, which becomes the shell's `$1`. Quoting `"$1"` preserves the filename.
Putting `"|"` directly in a command list passes a literal argument to the program;
it does not create a pipe. The same example is in `config.example.yaml`.

## Modes and keys

The header shows **NORMAL**, **VISUAL**, **SEARCH**, **COMMAND**, **SHELL**, or the
active dialog. Letters are actions in Normal mode; use `/` to search filenames.
Typing in a dialog, command, shell input, or Search mode enters text normally.

In Yes/No-only confirmations, **h/l** toggle the selection just like **Left/Right**
or **Tab/Shift+Tab**. **Y/N** select Yes/No directly; **Enter** accepts and **Esc**
cancels. Dialogs with text inputs keep **h/l** as text.

Editable fields show a terminal cursor at the insertion point: mkdir, rename,
change directory, copy/move destinations, commands, wildcard input, SSH targets,
archive names, and searches in the main browser, F9 chooser, and MCD tree.
Long input scrolls to keep the cursor visible, including wide Unicode text.
The cursor is hidden on buttons, selectors, confirmations, and read-only dialogs;
in the archive dialog it appears only when the name field is focused.

| Key | Normal-mode action |
| --- | --- |
| `hjkl` / arrows | Move entries; `h/l` move between file columns |
| Enter | Enter directory or view file |
| Backspace | Parent directory |
| `~` / `\` | Home / root directory |
| `gg` / `G`, Home / End | First / last entry |
| Ctrl+D / Ctrl+U | Half-page down / up |
| PgUp / PgDn | Full page up / down |
| `H` / `L` | Back / forward directory history |
| `/` | Incremental, case-insensitive substring search; entries remain visible |
| `n` / `N` | Next / previous search match, wrapping at either end |
| Space | Mark/unmark current entry and advance |
| `v` | Start/end range selection; moving extends or shrinks the range |
| `*` | Invert selection |
| Ctrl+A / Alt+U | Select all when no files are marked; otherwise clear all marks |
| `+` / `-` | Select / deselect by wildcard |
| `c` / Insert / Alt+C | Copy |
| `M` / F6 / Alt+M | Move |
| `m`, then `a`–`z` | List bookmark slots and save the current folder to a letter |
| `'`, then `a`–`z` | List saved folders and jump to a bookmark |
| `r` / F2 / Alt+R | Rename current entry |
| `x` | Extract current/marked archives here with Ark |
| `C` (Shift+C) | Compress current/marked files or folders with Ark |
| `d` / Delete / F8 / Alt+D | Move current/marked entries to trash |
| `D` / Shift+Delete | Permanently delete with explicit confirmation |
| `.` / Ctrl+H / Alt+Z | Toggle hidden files |
| `!` | Run a shell command. For `fd` or `find`, Ctrl+C stops the command and opens partial results |
| `:` | vimdir command input: `cd`, `mkdir`, `q` only |
| `q` / `:q` | Confirm closing an open remote connection; otherwise exit to shell |
| Ctrl+Q / Alt+X | Exit vimdir to the local shell directory |
| Ctrl+Z | Suspend; `fg` resumes in the shell |
| `s` | Connect to SFTP or confirm disconnect in Normal mode |
| Tab in SFTP mode | Switch Local/Remote focus |
| `R` / `:rsync` in SFTP mode | Open the sync dialog for the highlighted directories |
| Esc | Normal: clear all marks and search; Visual: finish range and keep marks |

Backspace deletes a character from the search query, and Ctrl+U clears it.
Enter accepts the query and returns to Normal mode. Esc or Backspace on an empty
query restores the previous cursor and query while keeping marked files.
A query with no match reports that and restores its starting
cursor. Matching filenames are underlined. Search does not hide
nonmatching entries in uncapped directories; capped-directory results are described below. In Visual mode, the range includes the anchor and current
entry, excludes `..`, and adds to any preexisting marks. Press `v` or Esc to
finish the range while keeping its marks. In Normal mode, Esc deselects all
marked files in the active pane and clears the search.

Function keys remain: F1 help, F2 rename, F3 viewer, F4 external editor, F5
refresh, F6 move, F7 mkdir, F8 trash, F9 information, F10 MCD, and F12 menu.
**F11 is unbound.** Alt+1 and Alt+2 set local columns; Alt+3/4/5/6 are
unbound. SFTP mode fixes the layout to two panes. Alt+N/E/S/T sort by
name, extension, size, or modified time. Local, SFTP, and F9 directory listings
sort directories and all symlinks together before other entries. Alt+- reverses
the order within each group. Ctrl+R also refreshes.

**F12 opens the command menu for the active pane**, including SSH/SFTP
connect/disconnect, folder bookmarks, file operations, search, selection, sorting,
and navigation.
When connected, it also offers pane switching and rsync synchronization, and
labels Copy as upload or download. The remote pane omits local-only actions;
fixed SFTP panes omit column-count changes. Commands use the same behavior and
confirmations as their keyboard shortcuts. Up/Down or `j/k` moves through the
scrolling list, PgUp/PgDn moves a page, Home/End or `g/G` jumps to either end,
Enter runs the highlighted command, and Esc or F12 closes the menu.

In text inputs, Ctrl+U clears, Backspace edits, Enter accepts, and Esc cancels.
Paths support `~` and `~/`. Some terminals intercept Alt shortcuts; the Normal
mode and function-key bindings provide alternatives.

### File browser colors

The file browser uses your terminal's default foreground and background, so it
follows themes such as Breeze and Solarized. File colors use `LS_COLORS`, as with
`ls --color`: directories, links, executables, and configured filename suffixes
share the same rules in local, SSH, recursive-find, and F9 destination listings.
Dangling symlinks use the `or` color when configured and the ordinary `ln` color
otherwise.
When `LS_COLORS` is unset, standard file-type colors apply (blue directories,
cyan links, green executables); ordinary files use the terminal foreground.
Dotfiles receive no special color. Set `LS_COLORS` before launching vimdir;
explicit colors in that variable take precedence over terminal defaults.
The cursor uses reverse video; marked entries retain their file colors with a
`*` indicator and bold text. Dialog, menu, and status-bar palettes are unchanged.

### Directory bookmarks

Press **`m`** to list all bookmark slots **a–z**, showing each saved folder or
`[empty]`. Empty slots are dimmed; the highlighted slot keeps its selection color.
Press a letter to save the current directory in that slot; choosing an
occupied letter intentionally replaces it. Arrows, PgUp/PgDn, Home/End and Enter
also select slots. Esc cancels. Press **`'`** to list the saved folders, then a
letter or Enter to jump. Letters such as `j`, `k`, and `q` are bookmark names in
these dialogs. **Move is now `M` (Shift+M), F6, or Alt+M.**

In either bookmark list, use **Up/Down** to highlight an entry and press
**Delete** to remove that bookmark. The list stays open and the deletion persists;
the bookmarked folder and its contents are untouched. Removing the last saved
bookmark leaves an empty list. This also works in F9, and only changes the active
local or SSH user/host bookmark set.

Bookmarks persist in `$XDG_STATE_HOME/vimdir/bookmarks.yaml`, with
`~/.local/state` as the fallback. Local folders have their own set; SSH folders
have separate sets for each **(username, hostname)** pair resolved by OpenSSH.
Aliases resolving to the same user/host share bookmarks. Bookmarks do not open
connections or switch accounts: they navigate folders on the active side.
Logical directory paths, including symlinks, are preserved.

The **F9 copy/move destination browser** supports both `m` and `'`. Saving a mark
there stores the chooser's current folder, and jumping changes only the chooser.
F9 or **Use directory** returns the chosen folder to the destination field;
Enter in that field still performs the operation. Remote Move also supports F9,
using the active SSH user/host's bookmarks. Its browser starts at the entered
directory, which must exist; local choosers can start at a nearest existing parent.
F10/MCD remains local-only.

### Colon commands

```text
:cd PATH       change directory; bare :cd goes home
:mkdir NAME    create one directory
:fd GLOB       recursively find files/folders under the current directory
:ssh DEST [DIR] connect to an SSH alias or user@host, optionally in a remote folder
:rsync         open the sync dialog for the highlighted directory in each pane (SFTP)
:q             close remote with confirmation, or quit to shell when local only
```

The path is the entire remainder of the command, optionally enclosed in matching
single or double quotes, so `:cd "a directory"` and `:cd a directory` both work.
These are literal paths, with `~/` expansion; colon commands do not evaluate
shell code, expand variables, or implement shell flags. Unknown commands and
extra arguments to `:q` are errors. Use `!` for actual shell commands.

`:ssh myhost` connects immediately, using the same SFTP connection and recent-target
history as `s`. For a remote folder, use `:ssh user@host '/path with spaces'`.
Bare `:ssh` opens the connection prompt. Failed connections leave the target
editable in that prompt. Disconnect with `s` before connecting to another target.

### Recursive find

Use **`:fd *.rs`** to find matching filenames beneath the active directory,
locally or over SSH. F12 **Recursive find** opens the colon field with `fd `
already entered. The pattern is literal input, not a shell command, and does
not require `fd` or `find` to be installed.

Globs ignore case and support `*`, `?`, character classes such as `[a-z]` or
`[!a-z]`, and backslash escapes. A pattern without `/` matches filenames at any
depth. A pattern with `/` matches the path relative to the search root:
`:fd src/**/*.rs` includes `src/main.rs` and deeper matches, while
`:fd src/*.rs` matches only direct children of `src`. Quote a pattern containing
leading/trailing spaces, for example `:fd "a file?.txt"`. Invalid patterns remain
editable in the command field.

Results appear in one column with relative paths, including directory and
symlink indicators. The header shows the pattern and search root. `h/l` or
Left/Right scroll long paths horizontally. While results arrive, you can browse
them; marking and file actions wait until scanning finishes or stops. **Esc stops
the scan and keeps collected results.** Scans never descend into directory
symlinks; broken links can still match. The hidden-files setting applies to
files and entire directory branches. `.gitignore` rules are not applied.

A completed search with no matches shows **No hits found.** and a single focused
**OK** button. Enter, Space, or Esc closes the warning and find results, returning
to the previous directory view with its cursor, marks, and columns restored.
Canceled or incomplete scans retain their partial-result
status instead of claiming there are no matches.

Once scanning stops, ordinary marking and pane-supported file actions work on
the real paths. **Enter reveals the hit in its containing directory** and selects
it; F3 previews a file without leaving results. Copy/move puts each selected item
directly into the destination. Duplicate target names, existing targets, and
selections containing both a real directory and its descendants are rejected
before changes. Rename changes the filename in the hit's own parent directory.
Relative destinations, shell commands, and saved bookmarks use the search root.
Archives retain paths relative to that root. Existing confirmations still apply.

F5 refresh and completed mutations rerun the scan; surviving marks and cursor
identity are preserved. A new `:fd` query starts with no result marks. Esc clears
result marks/search first; with neither present, it restores the original
directory view, cursor, marks, and columns. Recursive find is not available
inside the F9 destination browser.

The same view also opens for [shell finder results](#run-fd-or-find-from-the-shell-dialog).

Results are capped at **5,000 hits** and labeled **Find LIMIT 5000**, never complete.
Stopped scans are partial; unreadable paths or traversal limits produce
**Find incomplete**, with an error count and F12 **Find errors** for details.
With `logging.errors` enabled (the default), every failed path is logged; the dialog retains the first 32 error samples.
Traversal stops descending at 512 levels or paths longer than 4,096 bytes.
The scanner streams directory entries through bounded queues rather than loading
whole directory trees. Cancellation discards late results; a blocked filesystem
call must return before the shared find worker can serve another scan.

## Large and slow directories

The main browser and F9 destination browser read directories on a background
thread. An ASCII `- \ | /` spinner runs in the status bar; after one second it
shows `reading dir PATH`. No loading popup interrupts navigation. Esc cancels a
pending navigation without changing cwd or history; `q`/Ctrl+Q exits the main
browser even during startup. File actions are blocked until the listing is ready.

Each listing retains at most **5,000 real entries**, plus `..`. At the cap, the
status bar shows **LIMIT 5000** and recommends `/` search. The initial listing
contains the first entries returned by the filesystem, then sorts that bounded
set; it is not the globally first 5,000 by name, size, or date. Counts, totals,
and select-all apply to the displayed set.

In a capped directory, `/` scans names throughout the directory and displays
matching entries, including entries omitted from the initial listing. Metadata
is read only for matching entries. Results are also capped at 5,000; refine the
query if the warning remains. Hidden-file visibility still applies. Enter accepts
the results, `n`/`N` moves among them, and Normal-mode Esc clears the query and
reloads the initial listing. Esc or Backspace on an empty query restores the
prior view, cursor, and query. Marks survive searches and still apply to
operations even when their files are outside the current results. Small-directory
search keeps nonmatching entries visible as before.

Local reads share one worker; each SFTP connection has a separate reader, with
at most one queued request per open browser.
Cancellation discards late results and stops reads between filesystem calls.
A blocked kernel filesystem call must return before the worker can read another
directory; the UI can still redraw, cancel, or quit. There is no disk-wide index
or complete filename cache. MCD remains a separate, synchronous tree browser.

## MCD directory tree

Press **F10** to open the tree with the current directory selected. Its ancestors
and immediate children are expanded. Enter chooses the highlighted directory;
Esc cancels without changing the browser directory. The chosen directory also
becomes your shell directory when you exit through the shell function.

- `j/k` or Up/Down, Home/End, `gg/G`, PgUp/PgDn move through visible directories.
- `l`, Right, or `+` expands a branch; `l`/Right again enters its first child.
- `h`/Left collapses an open branch or moves to its parent if closed. `-`
  collapses; `.` or Backspace moves directly to the parent.
- `/` searches expanded branches. Enter accepts the query. Esc or Backspace on
  an empty query cancels the search.
  In tree Normal mode, `n`/`N` find next/previous; Space or Ctrl+L finds next.
- F2 or F5 rereads the selected branch (discarding its expanded descendants).

Branches load on demand and follow the browser's hidden-files setting, including
the destination tree. Reopen MCD after changing that setting. Hidden ancestors
of the starting directory remain visible so its path stays reachable. Directory symlinks are
excluded to prevent loops. When opened from a symlink path, MCD shows the physical
branch; cancelling it preserves the browser's logical path. The tree is rebuilt
around the current directory on each opening; it does not scan the entire disk or maintain an on-disk index.
A limit of 5,000 visible directories produces an explicit error if reached.
Unreadable or vanished branches show an error inside MCD and keep the tree open.

## SFTP and directory synchronization

Press **`s`** in Normal mode and enter an SSH alias, optionally followed by a
remote directory, for example `storage /data` or `storage '/data with spaces'`.
Without a directory, browsing starts in the remote account's home. OpenSSH
handles `~/.ssh/config`, identity files, agent authentication, host-key checking,
ports, and jump hosts. Vimdir temporarily returns the terminal to OpenSSH for
authentication prompts; it does not read private keys or store passwords.

The connection prompt lists recent successful targets, newest first. **Up/Down**
recalls history; Down past the newest entry restores your unfinished draft.
Type a prefix and press **Tab / Shift+Tab** to cycle matching saved targets,
including their remote directory. While completion is active, **Down/Up** cycle
forward/backward through the same matches. **Left/Right, Home/End, Backspace/Delete** edit
the field, and **Ctrl+U** clears it. Enter is always required to connect; Esc
cancels. Connection and initial-directory errors keep the entered text available
for correction in the same dialog.

The last **50** distinct successful targets persist in
`$XDG_STATE_HOME/vimdir/connections.yaml`, falling back to
`~/.local/state/vimdir/connections.yaml`. Only the host and optional directory are
saved, with owner-only file permissions; credentials remain with OpenSSH. Reusing
a target moves it to the top. Failed and cancelled attempts are not saved.
Remove this file to clear history. Completion uses these saved targets, so it
does not contact a server while you type. History writes are atomic and the
stored file is bounded to 64 KiB. Invalid history files produce an error naming
the file instead of silently discarding entries.

The left pane is local and the right pane is remote. **Tab** switches focus;
the `>` label and bright cyan cursor identify the active side. The other cursor
uses muted gray without bold text; switching focus preserves both positions for
rsync. Each side keeps its own cursor, marks, history, search, and hidden-file
setting. Enter opens folders, Backspace goes up,
`H/L` browses history, and `.` or Ctrl+H toggles hidden files. Remote listings
have the same spinner, cancellation, 5,000-entry display cap, and whole-directory
search as local listings. Network reads use a separate worker. Press **`s`**,
**`q`**, or **`:q`** in either pane to open **Close remote?** with No selected.
The **Disconnect SSH/SFTP** item in the **F12** command menu opens the same
dialog. Y then Enter closes the connection and restores the previous local column
layout. Enter on No or Esc preserves both panes, their cursors and marks.
**Ctrl+Q / Alt+X** exits vimdir from the browser and hands the local directory
back to your shell.

Tab is unbound in the local browser; Enter opens directories/files. Dialogs keep
their own Tab navigation.

**Copy (`c`, Insert, Alt+C):** marked entries in the focused pane are sources;
without marks, the highlighted entry is used. The destination dialog starts at
the other pane's current directory; edit it or Tab to a destination bookmark,
then press Enter. The confirmation shows direction, host, paths, and count;
No is initially selected. Press **Y then Enter** to copy. Local OpenSSH `scp`
transfers regular files over SFTP. Vimdir traverses folders and copies symbolic
links as links. When a regular file would replace an existing
regular file, **Yes** overwrites it and **No** skips it. **All** overwrites this
file and every later file conflict in the transfer. **None** skips this file and
every later conflict. New files are copied with either choice. Use arrows or Tab
to choose, Enter to apply, or Esc to cancel the transfer. The initial choice is
No. Upload overwrites require the SFTP server's atomic `posix-rename` extension.
Existing directories and symlinks are refused. Sources and marks are preserved.
The status bar shows the current item and counts bytes from completed files.
Esc cancels the transfer. Partial work may remain after cancellation or failure.
Inspect the operation log for the affected paths.

**Remote mutations:** `r`/F2 renames the cursor entry, `M`/F6 moves marked/current
entries to a path on the same server, and F7 or `:mkdir` creates a directory.
Existing rename/move destinations are refused. Cross-filesystem remote moves fail
explicitly; cross-machine moves are not implemented. **D/Shift+Delete** performs
confirmed permanent removal, recursively for folders and without following
symlinks. Remote `d`/Delete/F8 reports that trash is unavailable; it never turns
into permanent deletion. Remote editing, `!`, Ark, and MCD remain available on
the local pane. F12 works on both panes and lists the actions available for the
active side, including SSH/SFTP disconnect, pane switching, and rsync.

**Remote preview (F3 / Enter on a file):** files strictly smaller than **10 MB
(10,000,000 bytes)** are downloaded using remote `gzip`, then decompressed locally
and opened with the configured extension viewer or `$PAGER`/`less`. Larger files
show a warning; copy them locally to view them. The size is checked again before
downloading, and decompressed output is independently bounded in case the source
grows. Esc cancels a pending download; the status bar shows progress.

Preview requires `gzip` on both machines and SSH shell-command access, so an
SFTP-only account cannot use it. No additional Cargo dependency is required.
Each preview uses a private temporary directory, with a compressed copy and a
decompressed file retaining the original filename for viewer associations. Both
are removed on cancellation, failure, or viewer exit. Configure GUI viewers with
their wait/foreground option: a detached viewer may otherwise lose its temporary
file. This is a read-only snapshot; viewer edits are never uploaded. Preview
preserves the pane, cursor, selections, and local shell directory.

**Directory sync (`R` or `:rsync`):** highlight a directory in each pane. Type
`:rsync` without arguments or press `R` to open the same dialog. It captures
those two paths and defaults to copying contents from the focused side to the
other side. Directory names may differ; no extra containing folder is added.
Marks, search, hidden-file settings, and the display cap do not limit the contents
rsync processes. The operation updates existing destination files.

Inter-host copy, rsync, and close-remote confirmations use a plum background and
amber accents, distinct from local dialogs. Direction/path headings, checkboxes,
and focused buttons are color coded; enabled rsync deletion is highlighted red.

| Option | Default | Effect |
| --- | --- | --- |
| `-a` Archive | On | Recursive archive mode, including symlinks, timestamps, permissions, owner/group, and special files where permitted |
| `-u` Update | On | Skip destination files with newer timestamps |
| `-z` Compress | On | Compress data during transfer |
| `--delete-delay` | Off | Permanently remove destination-only entries after transfer |

Use Up/Down or Tab to change fields and Space/Left/Right to toggle options or
direction. Cancel starts selected. **Preview** invokes a dry run with itemized
changes; press Enter after reading it to return to the same dialog. **Sync**
runs the selected operation. Preview is advisory: files can change before Sync.
With Archive unchecked, vimdir still uses `-rlt` for recursive copies preserving
links and timestamps. OpenSSH connection settings are shared with rsync.

An SFTP-only account supports browsing and copy. Directory synchronization
requires `rsync` on both machines and permission to execute a remote POSIX shell
command.
Rsync paths are passed literally, including spaces and wildcard characters;
non-UTF-8 remote directory names currently require SFTP copy instead of rsync.
Missing tools and connection failures are reported explicitly. Private SSH
control folders are transient under `/tmp/vimdir-{UID}/` by default;
enable `logging.ssh` to record their lifecycle;
a crash may leave an empty `ssh-*` folder there.

## Extract here

Press **`x`** in the browser to open extraction confirmation for the marked
archives, or the highlighted archive if none are marked. The dialog lists the
archive count and filenames under **Input archive(s)**, followed by the output
folder under **Extract into**, with **No** selected by default.
Press **Y then Enter** to start; **N then Enter**, Enter on the default No, or
**Esc** cancels while preserving marks. Left/Right, h/l, or Tab also switch Yes/No.
Ark starts only after confirmation, using the captured list of archive paths.
Vimdir invokes the external program directly:

```sh
ark --batch --autodestination --autosubfolder ARCHIVE...
```

Ark supplies Dolphin's automatic-folder behavior: multiple top-level entries
get an archive-named containing folder; a single file or a single top-level
folder extracts directly beside the archive. Archive formats and any password,
progress, collision, or extraction dialogs are handled by Ark. Select archives
before invoking this action; vimdir does not maintain a separate format whitelist.

Vimdir waits for Ark to exit, then refreshes the directory without an extra Enter
prompt. Marks remain on surviving archive files. A nonzero exit is reported and
partial extracted files may remain; inspect Ark's own messages as well. Vimdir
does not delete the source archives. No target paths means no Ark invocation.

If `ark` is not available on `PATH`, an **Ark required** alert asks you to install
it. Ark is a runtime dependency for this shortcut; there are no new Cargo or
system-library build requirements. `x` remains ordinary text in Search and input
modes and is disabled in the navigation-only F9 chooser.

## Compress

Press **`C` (Shift+C)** to compress marked files/folders, or the highlighted entry
when nothing is marked. The dialog offers **`.tar.zst`, `.zip`, `.tar.gz`, `.7z`**
in that order. It shows an editable name without the extension, the output folder
(the current directory), and a live preview of the combined filename.

The suggested name is the single input's stem, or the current directory's stem
for multiple inputs. Only the last extension is removed: `example.tar.gz`
suggests `example.tar`; a folder named `project.release` suggests `project`.
At the filesystem root, the multiple-input fallback is `archive`.

The format field starts focused: choose an extension with **Left/Right**.
**Up/Down** moves between format, name, and the button row; **Left/Right**
selects OK/Cancel on that row. **Tab / Shift+Tab** also changes fields.
**Ctrl+U** clears the name. **Enter** starts compression, except on the Cancel
button; **Esc** or Enter on Cancel closes the dialog without running Ark.
`C` remains text in Search/input modes and is disabled in the F9 chooser.

Vimdir calls `ark --add-to OUTPUT INPUT...` directly, passing relative input
names as separate arguments. Ark chooses the format from the output extension.
All four formats were verified with the installed Ark; availability elsewhere
depends on the distribution's Ark plugins, compression libraries, and helper
packages. Vimdir needs no separate implementation per format and no additional
Cargo dependencies. Install the appropriate Ark backend if a format is unavailable.

Existing outputs, including symlinks, are refused. Ark writes into a private
working folder beside the destination; after a successful exit and a nonempty
regular output file, vimdir publishes it without replacing an existing file.
Failures remove the working folder and preserve inputs. A process crash can
leave a `.vimdir-compress-*` folder; enable `logging.archives` to record its lifecycle.
Ark handles passwords, progress, and backend errors in its own dialogs. Some Ark
errors can return exit status zero; vimdir checks that an output was produced
but does not perform an archive-integrity test. Inspect Ark's messages too.
Afterward the directory refreshes and surviving marks remain selected.
Missing `ark` shows the same installation alert as extraction.

## File information (F9)

F9 in the main browser shows the highlighted entry's existing metadata and adds
the description from **`file --brief -- PATH`** when the optional `file` command
is available. For local entries, the metadata includes size, permissions, owner,
group, symlink status, and modification time. Filenames are passed as literal
arguments, including spaces, quotes, and shell metacharacters.

On the SSH pane, classification runs on the server through the existing SSH
connection; the file is not downloaded. Remote size/directory/symlink details
remain visible if `file` is missing or shell execution is restricted. Missing
tools are identified in the dialog; failed commands, empty output, timeouts, and
excessive output produce an explicit diagnostic alongside the metadata. Output
and execution time are bounded. Esc cancels an active remote information request.

The F12 **File information + optional type** action uses the same behavior.
F9 inside a copy/move destination browser still chooses its current directory.

## File operations

Operations apply to marked entries, or the current entry if nothing is marked.
Rename always applies to the current entry. Copy/move accept an existing target
directory, or a new filename for a single entry.

The initial copy/move dialog lists saved folder bookmarks when available.
**Tab / Shift+Tab** cycles through the text field and bookmark rows; **Up/Down**
moves through the focused list. **Enter** uses the focused destination. Cycling
preserves your typed path, and the text cursor appears only while editing it.
SSH uploads show the destination SSH user's bookmarks; downloads show local
bookmarks. Transfers still require confirmation after choosing a destination.

In the local copy/move destination field, type a path, press **F9** for a smaller
file-browser window, or press **F10** for MCD. Local choosers start at the typed
directory, or its nearest existing parent if the full path does not exist.
Relative paths and `~/` use the same rules as the text field.

The F9 browser shows files and folders using the main browser's columns and
navigation. `hjkl`/arrows, `gg/G`, half-page/page movement, Backspace, home/root,
`H/L` history, case-insensitive `/` search with `n/N`, and `.`/Ctrl+H for hidden files
work there. Hidden-file, sorting, and column settings start from the main
browser; changes inside the chooser do not affect the source browser.

- Enter opens the highlighted folder. Files are visible for context but never
  open or execute.
- F9 chooses the **current directory** and returns it to the destination field.
- Tab/Shift+Tab cycles between the file list, **Use directory**, and **Cancel**;
  Enter activates the focused button.
- Esc or `q` cancels the chooser and restores the unchanged destination field.
  While searching, Esc or Backspace on an empty query cancels the search and
  returns to the destination browser.
- `m` lists slots for saving the chooser's folder, and `'` lists its saved folders
  for jumping. Esc closes a bookmark list before cancelling the chooser.
- Copy, move, trash, permanent delete, rename, viewer/editor, mkdir, refresh,
  shell/colon commands, selection, and unrelated dialogs are disabled in the chooser.

In MCD, Enter returns the highlighted directory to the field; Esc cancels.
Chosen directories have a trailing slash so you can append a filename. Edit the
result if needed, then press Enter **in the destination field** to execute the
copy/move. Another Esc in that field cancels the whole operation. The source
directory, marked files, and pending operation stay intact while choosing.
This flow has two dialog levels; F9 in the main browser remains file information,
and F10 there remains directory-tree navigation.

Existing targets are refused, including dangling symlinks. Directory copies
preserve symlinks without following them. Same-filesystem moves use Linux's
atomic no-replace rename without an extra prompt.

Cross-filesystem moves show a **Cross-filesystem move** confirmation explaining
that copying and removing the sources may take a long time. Cancel is the
default. Press Y then Enter to proceed; Esc or Enter on Cancel returns to the
unchanged destination field. Known cross-filesystem batches are detected before
any entry moves. If the kernel later reports an unexpected cross-device boundary,
vimdir still asks before copying the remaining entries.

After approval, each cross-filesystem entry is copied, the destination data and
directory are synchronized, and only then is its source removed. File contents
are streamed; whole files are not loaded into memory. A copy/synchronization
failure preserves that source and may leave a partial destination. Earlier
entries may already have completed, and a source-cleanup failure can leave data
at both locations. Inspect the dialog/log and both paths; vimdir does not overwrite
or automatically roll back partial work. Cross-filesystem moves use the same
permission/metadata rules as copy, described below. Rename (`r`) remains an atomic
rename; use Move (`M`) to authorize a cross-filesystem transfer.

`d`/Delete/F8/Alt+D move entries to the desktop trash
using the `gio trash` executable. GIO must be installed at runtime and on `PATH`;
no GTK/GIO library or extra dependency is needed to build vimdir. There is no shell
involved in trashing, and filenames are passed as separate arguments.

`D`/Shift+Delete permanently removes entries and explicitly labels its confirmation.
Both confirmations list affected entries and default to Cancel. Press Y (or use
arrows/Tab) to select **Yes**, then Enter to confirm. Esc cancels; Enter on the
default Cancel leaves files untouched.
Removing a directory includes all of its contents. Trashed items can be recovered
through the desktop trash or GIO's restore command; vimdir does not yet include a
trash browser. `gio trash --list` lists trash entries.

If GIO is missing or a filesystem refuses trashing, vimdir shows the error and
stops the batch. It never falls back to permanent deletion. Earlier entries in
the batch may already have been trashed; those remain recoverable.

Local file operations run in the foreground; SFTP jobs show progress and support
Esc cancellation. An error can leave partial work; the error message and operation
log identify paths. No automatic retries or rollback.
Permissions are preserved by copy, but ownership, hard-link relationships,
filesystem attributes, and modification times are not preserved.

Locally, F3, Enter on a file, Alt+V, and menu View run the configured extension
viewer or the external pager in the displayed directory. It receives the original
file path, without a vimdir preview size cap or text conversion. Quit the pager
(`q` in `less`) to return immediately to the
same cursor, marks, and logical cwd; no extra Enter is required. The pager controls
its own keys, file-format handling, and resource use. F1 and menu Help also use
`$PAGER` (default `less`), independently of file-extension viewer associations.
In less, `/` searches, `n`/`N` find the next/previous match, and `q` returns
immediately to vimdir with cwd, cursor, and marks preserved. Help is embedded in
the binary and written to a private temporary file, removed when the pager exits
or fails to launch. Errors and file information still use small internal dialogs.

F4 uses `$EDITOR` as an executable path (no embedded arguments), defaulting to
`vi`. Shell commands run under `$SHELL -c` (Bash, Zsh, or a POSIX shell) in the displayed
directory; most commands wait for Enter after they finish. Finder commands open
their result view automatically. The shell's final working directory
is passed back to vimdir, so `cd /`, `cd ..`, `cd "a directory"`, `cd`, and `cd -`
update the browser and the directory returned to your shell on exit. Compound
commands also report their final directory, including when the last command fails.
A subshell such as `(cd /)` does not change the command shell's directory.
`exec` replaces the command shell and bypasses its directory handoff. Executables are not launched by Enter: use
the shell-command dialog when you want to run one.

### Run `fd` or `find` from the shell dialog

In a local pane, press `!`, type `fd '\.rs$'` or `find . -name '*.rs'`, and press
Enter. The command streams its output to the terminal, then Vimdir opens the
printed paths in the same results view as `:fd`. If the search is taking too long,
press **Ctrl+C** to stop it and browse the results collected so far.

Vimdir captures stdout from commands beginning with `fd`, `fdfind`, or `find`.
Use `fd -0` or `find ... -print0` for filenames containing newlines. Vimdir uses
`stdbuf` to stream GNU `find` output. F5 updates metadata and removes missing paths
from the captured results without rerunning the command.

### Filenames in shell commands

When you open `!`, vimdir snapshots the marked paths. If nothing is marked, it
uses the highlighted file or directory. The parent entry `..` is excluded, so
there may be no paths. The input dialog shows the count and macro hints.

```sh
cp -- $@ /tmp/       # copy all marked files, or the highlighted entry
eog $@              # open the supplied file(s)
eog $1              # open only the first supplied path
printf '%s\n' $@    # inspect the supplied paths
cd -- $1            # enter a highlighted/marked directory
```

**No quotes needed:** `$@` and `$1` are vimdir macros. Before running the command,
vimdir literally replaces `$@` with `"$@"` and `$1` with `"$1"`. The shell then
receives paths as separate positional arguments, preserving spaces, quotes,
wildcards, Unicode, newlines, and other filename bytes. Filenames themselves
are never inserted into shell source code.

This is simple text replacement everywhere in the command: it does not inspect
quotes, escapes, comments, or shell syntax. Do **not** add quotes around these
macros. For native shell expressions in more elaborate commands, use braced
forms such as `"${@}"` and `"${1}"`, which vimdir leaves unchanged. `$#` still
reports the path count. `$path` is the viewer-configuration placeholder; vimdir
does not set a `$path` variable in shell mode.

Marked paths are supplied in deterministic path order. Paths are absolute and
retain logical symlink names, so they keep referring to the original location
even after a command changes directory. The command text itself is not a file
argument. Unmarked files are not included when marks exist.

Editing a command cannot change its captured paths; Esc cancels without running
anything or clearing marks. Open `!` again after changing your selection to take
a new snapshot. Commands without file arguments, such as `pwd`, work as before;
when the cursor is on `..` and nothing is marked, `$#` is zero.

## Temporary files and logs

Vimdir groups its temporary files under **`/tmp/vimdir-{UID}/`**, where `{UID}` is
your numeric user ID. If `TMPDIR` is set, it uses `$TMPDIR/vimdir-{UID}/` instead.
The base must be absolute and exist; the per-user directory is created with mode
`0700`. A symlink, different owner, or incorrect permissions causes an explicit
error rather than a fallback to loose files in `/tmp`.

| Resource | Name inside the per-user directory | Lifetime |
| --- | --- | --- |
| Session log | `vimdir-{UID}-{PID}-*.log` | Created on first enabled event; retained after exit; no rotation or expiry |
| Pager help | `vimdir-help-*.txt` | Removed after the help pager exits |
| Remote preview | `vimdir-preview-*/` | Removed after viewing, cancellation, or a handled failure |
| SSH control socket | `ssh-*/s` | Removed when the connection is closed |
| Shell cwd handoff | `vimdir-cwd.*` | Removed by the wrapper after exit; kept while suspended |

Logging is configured in the same `vimdir/config.yaml` as viewer associations:

```yaml
logging:
  errors: true
  ssh: false
  files: false
  navigation: false
  archives: false
  viewers: false
  bookmarks: false
  app: false
```

These are the defaults, including when the file or section is absent. Errors
remain visible in the UI regardless of logging settings. `errors` controls all
failure records independently: `ssh: false` suppresses SSH diagnostics but still
logs SSH failures when `errors: true`. Feature switches enable diagnostic traces:

| Switch | Diagnostic events |
| --- | --- |
| `ssh` | SSH/SFTP, transfers, sync, remote previews, connection history |
| `files` | Local file metadata, copy, move, rename, trash, deletion |
| `navigation` | Local directory listings, MCD, recursive traversal |
| `archives` | Archive extraction, creation, and staging |
| `viewers` | Local viewers and editors |
| `bookmarks` | Bookmark storage and access |
| `app` | Configuration, terminal lifecycle, help, temporary resources, shell commands |

Omitted feature switches are false. Unknown keys and non-boolean values are
errors; restart after editing. There is no `verbosity_level` option.
Set `errors: false` and leave all feature switches false to disable file logging.

The log is created only when the first enabled event occurs. A successful session
with default settings creates no log. When a log exists, its filename is printed
on exit and shown in relevant error details. Lines include timestamp, severity,
feature, and operation paths, not file contents. Normal cancellation is diagnostic.
Crashes may leave temporary resources for inspection; existing logs remain until
you remove them or the temporary directory is cleaned. Archive working folders
stay beside their destination so publication can use an atomic rename on that
filesystem.

The shell wrapper asks the binary for the validated temporary directory. You can
inspect the same path without starting the terminal UI:

```sh
command "${VIMDIR_BIN:-vimdir}" --print-temp-dir
```

After upgrading, rebuild or reinstall your binary and re-source
`shell/vimdir.sh` so handoff files follow the same layout. Existing logs from older
versions are not moved automatically by the application.

## Operational errors

`[VIMDIR-15]` means recursive find could not inspect a path or reached a traversal
limit. Results are incomplete. Use F12 **Find errors** and the operation log to
identify the affected paths, fix permissions or connectivity, and press F5 to
rescan. A result limit requires a narrower pattern or search root.

`[VIMDIR-1]` means a requested operation failed. Read the dialog and log for the
source/destination paths, inspect for partial copies, and fix the named cause
(e.g. permissions or an existing target) before trying again. Nothing retries
or deletes a partial destination automatically.

`[VIMDIR-2]` means an MCD branch could not be opened or refreshed. Check the named
path and its permissions, or collapse branches if the visible-node limit was
reached. Select another branch or press Esc to return.

`[VIMDIR-3]` means GIO could not trash an entry or its result could not be verified.
Check whether `gio` is installed and inspect the reported error and source path.
Fix the cause before retrying, or choose Shift+Delete deliberately if permanent
removal is desired. No permanent removal is attempted by the trash operation.

`[VIMDIR-4]` means the F9 destination browser could not open or navigate a directory,
or could not put its path into the text field. Inspect the named path and
permissions. The browser or destination field remains open so you can correct
it or cancel; the pending copy/move is preserved.

`[VIMDIR-5]` means a cross-filesystem move failed while copying, synchronizing,
or cleaning up its source. A copy/sync error leaves that source intact; inspect
and remove any partial destination before retrying. For a cleanup error, the
copy completed: inspect both paths before deciding which remaining source
entries to remove. Earlier entries in the batch may already have moved.

`[VIMDIR-6]` means a background directory read failed. Check the named path,
permissions, and mount availability, then refresh or navigate again. Failed
navigation keeps the previous cwd and history; cancelled results are discarded.

`[VIMDIR-7]` records less returning status 1. This can mean that its binary-file
question was declined or that the file could not be read. Check the file path
and permissions if you intended to view it; declining requires no action.

`[VIMDIR-8]` means vimdir could not find `ark` for extraction or compression.
Install Ark and ensure `ark` is available on `PATH`, then retry `x` or `C`.

`[VIMDIR-9]` indicates an SSH/SFTP connection or control-folder cleanup problem.
Check OpenSSH's messages, your host alias/configuration, remote SFTP access, and
the logged temporary control-folder path. Reconnect with `s` after correcting it.

`[VIMDIR-10]` records remote operation failures or cancellation. Inspect the source
and destination paths in the log, permissions, connection state, and any partial
destination work. Rename/move errors can also indicate an existing target or a
remote filesystem boundary. Copy failures preserve sources; batch mutations may
have completed earlier entries before failing.

`[VIMDIR-11]` records remote preview refusal, download/decompression failure, or
temporary-file cleanup failure. Check the size limit, `gzip` on both machines,
remote shell-command permissions, and the logged temporary paths. A refused or
failed preview never changes the remote source. If cleanup failed, remove the
named preview directory after the viewer has exited.

`[VIMDIR-12]` means a successful connection could not be saved to recent history.
The connection stays open. Check the named state directory and file permissions;
correct the problem before reconnecting. Unknown or malformed history entries
must be corrected in the named file, or remove the file to clear history.

`[VIMDIR-13]` records a bookmark read/write or unset-slot error. Check the named
state file and directory permissions, or choose an assigned letter. Malformed
files are rejected without replacing them. A failed jump keeps the previous
directory; an unavailable folder can be reassigned with `m` from a valid folder.

`[VIMDIR-14]` indicates that optional file identification failed, timed out,
returned no description, or exceeded its output limit. Existing metadata remains
available. Check `file` on the active side and, for SSH files, remote shell access
and connection diagnostics. A missing optional `file` executable is reported as
unavailable instead of this error.

This version implements local/SFTP browsing, local MCD, and file management.
Directory bookmarks, viewer associations and recent connection targets persist;
sorting, column count, and hidden-file preferences are not saved across launches. Internal archive
browsing, FTP, DOS execution, and custom key bindings are not implemented.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
cargo build --locked
```

Use the sequential test command for the full PTY suite: parallel fixtures can
vanish while another test scans `/tmp/vimdir-{UID}/`, causing an unrelated listing failure.

An opt-in runner can use your existing passwordless **`ssh localhost`**:

```sh
source ~/usr/activate_python.sh
python tests/sftp_localhost.py
```

It verifies that localhost reaches the same user and shared `/tmp` filesystem,
then runs the real terminal SFTP/rsync checks in a disposable
`/tmp/vimdir-{UID}/vimdir-sftp-localhost-*` directory. Your existing OpenSSH
configuration and keys provide authentication; the test does not inspect private keys, update
known-host files, or start/stop SSH services. Localhost must already be trusted,
with `rsync` and `gzip` available remotely. Local prerequisites are Cargo, Bash, OpenSSH 9.0 or later,
rsync, gzip, Python, and `logzero`. This runner needs no PM2. Fixtures are removed even
when a check fails, and an outer sentinel verifies that synchronization leaves
unrelated test data unchanged.

Alternatively, the real-protocol SFTP tests can run through a disposable localhost
SSH server managed in the `vimdir-sftp-e2e` PM2 namespace:

```sh
source ~/usr/activate_python.sh
python tests/sftp_e2e.py
```

This harness additionally requires `pm2`, `sshd`, `ssh-keygen`, `rsync`,
`hashed_util`, and `logzero`. It generates temporary host/client keys and isolated
SSH configuration, never reading production keys. It verifies actual uploads,
downloads, symlinks, mutations, overwrite choices, cancellation, browsing, capped
search, rsync defaults/direction/preview/deletion, and local shell cwd handoff.
Remote preview checks cover F3/Enter, gzip transfer, private temporary files and
cleanup, size refusal, fresh metadata, cancellation, and missing tools/viewers.
Unit tests also verify decompressed-size limits against real gzip output.
An absent-server negative control checks failure without data changes. The
namespace, fixture files, and test logs are cleaned afterward. For interrupted
runs, remove the namespace with `pm2 delete vimdir-sftp-e2e` and inspect the logged
temporary fixture path.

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
preserving the source directory and marked set for copy/move. Modal tests cover
hjkl, `gg/G`, half-page movement, Search/Normal separation, `n/N`, hidden files,
range selection and cancellation, `H/L` history, colon commands, and MCD search.
F9 chooser tests cover copy/move, marked files, hidden directories, history,
selection/cancellation buttons, editing the chosen path, and blocked file actions.
A test-only terminal parser checks rendered screen text across incremental redraws;
it does not add a runtime dependency to the installed binary.

Symlink-navigation tests use distinct logical and physical parents and check
Backspace, `..`, colon commands, nested paths, history, shell commands, direct
exit, startup `PWD`, failed navigation, and MCD cancellation under Bash, Zsh,
and `/bin/sh`. They assert both logical and physical shell cwd, with an ordinary
directory as a negative control. F9 tests also verify that copying through a
logical destination reaches the actual target and preserves the source.

Cross-filesystem move tests use actual distinct filesystems and fail if the check
would be vacuous. Sources default to the system temporary directory and targets
to this repository's `target/`. If both are on the same filesystem, set
`VIMDIR_CROSS_FS_TEST_DIR` to a writable directory on a different filesystem before
running `cargo test`. The tests verify pre-copy confirmation, cancellation,
Unicode/binary payloads, directories, symlinks, cancelled-batch retry, copy
failure, destination collisions, and source preservation. Fixtures are removed
afterward.

Loading tests compile `tests/slow_directory.c` with the system C compiler (`cc`)
as a test-only preload shim. It gates one exact directory read while the real
binary runs under a PTY, verifying animated ASCII feedback, startup, cancellation,
stale-result rejection, blocked file actions, and F9 preserving marks and input.
An ungated directory is the negative control. A separate fixture exceeds the
entry limit and checks the warning, select-all bound, and beyond-cap search in
both browsers against actual filesystem copies and the final shell cwd.

Pager tests use a controlled external executable under the real PTY. They check
F3/Enter/Alt+V/menu dispatch, the default `less`, quoted program paths and arguments,
full file delivery beyond the old preview cap, inherited lesspipe variables,
immediate return, and cursor/mark/logical-cwd preservation. Failure checks cover
missing executables, invalid configuration, and nonzero exits. Filename shell
metacharacters remain literal; unrelated files are negative controls. Binary-prompt
tests require the real `less` executable on `PATH`; they verify the visible key
cues, Enter/No declining without an error dialog, Yes opening the file, and a
plain-text negative control.

Help tests cover F1/menu dispatch, pager arguments, viewer-association bypass,
private temporary-file cleanup, failures, and cursor/selection/cwd preservation.
A real `less` check verifies the default pager and searching beyond the first screen.

Command-menu PTY tests check scrolling, SSH/SFTP discovery, and connection-prompt
dispatch. The disposable SSH suite checks menu availability on both panes, remote
rename against the filesystem, pane switching, and disconnect, with an untouched
remote file as a negative control.

Directory-bookmark tests cover occupied/empty slot lists, reassignment, persistence,
highlighted-slot deletion in both lists (including the last slot), logical paths,
a–z validation, atomic writes, concurrent updates, and separate local
and SSH user/host sets. PTY tests verify F9 copy/move results against files on disk;
the SSH suite also verifies remote F9 moves and reuse after reconnecting with an
explicit username for the same account and host.

Temporary-path tests verify the per-user directory, ownership and permissions,
symlink rejection, session-log placement, lazy error-only defaults, feature filtering,
fully disabled logging, help and shell-handoff cleanup, and
unrelated-file preservation. The SSH suite verifies that control sockets and
preview caches are created under the scoped directory before checking cleanup.

Connection-prompt tests isolate state under temporary HOME/XDG directories and
verify history recall, completion, draft restoration, Unicode editing, retained
failed input, and cancellation preserving marks/data. History unit tests cover
atomic saves, deduplication, bounds, and malformed files. The opt-in SSH runners
also verify saving a successful target, reconnecting from a new process, and
rejecting an invalid initial directory without saving it.

Viewer-configuration tests cover case-insensitive and compound extensions,
`$path` placement, literal arguments, non-UTF-8 filenames, config location and
precedence, a fixed session snapshot, pager fallback, duplicate/unknown/invalid
configuration, and a missing viewer without fallback. Config fixtures are
isolated from the user's `XDG_CONFIG_HOME` and removed afterward.

Shell filename tests drive Bash, Zsh, and `/bin/sh` through the real PTY. They
check marked-file priority, cursor and directory fallback, exclusion of `..`,
bare `$@`/`$1` macros and `$#`, deterministic ordering, prompt hints, cancellation, actual
copies, and cwd handoff. Filenames include spaces, quotes, Unicode, newlines,
wildcards, shell metacharacters, and non-UTF-8 bytes. Unselected files and
nonexecuted filename text provide negative controls.

Extraction shortcut tests put a controlled Ark executable on `PATH` and verify
confirmation before invocation, default-No/Enter/N/Esc cancellation, flags, literal
archive arguments, marked-file priority, directory refresh, retained marks, and
nonzero/cancelled operation recovery. An isolated `PATH` with no Ark
checks the install alert; Search/input/F9 and parent-entry cases are negative
controls. Source files and final shell cwd are checked independently on disk.

Compression tests cover format order, single/multiple-input stem suggestions,
name editing and previews, cancellation, marked inputs, overwrite refusal,
publication races, missing Ark, and failure cleanup. A real-Ark PTY test creates
all four formats and checks member payloads using independent `tar`/`7z` readers,
with an unselected file as a negative control. Running that test requires `ark`
with all four format backends, `tar`, `zstd`, and `7z`; Qt runs offscreen.

Suspend/resume tests use interactive Bash and Zsh with a controlling PTY. They
verify the kernel's stopped-job state, terminal ownership and settings, `fg`,
preserved cursor/marks/dialog input, and the final shell directory. Unchanged
source payloads and the absence of an archive provide negative controls.

The new Rust code is MIT licensed. The supplied MDIR binaries/documentation and
LinM retain their own licenses; this project's license does not relicense them.
`dos/` and `linm/` contain reference material.
