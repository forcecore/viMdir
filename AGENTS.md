# Repository Guidelines

## Project Structure & Module Organization

Vimdir is a Rust 2024 Linux terminal file manager using Crossterm/Ratatui.

- `src/app.rs`: application state, modal input, command dispatch, and pager help.
- `src/ui.rs`: rendering and help.
- `src/menu.rs`: F12 command definitions, bindings, and pane-specific availability.
- `src/files.rs`: filesystem operations, operation logging, and validated per-user temporary paths.
- `src/file_info.rs`: optional, bounded file(1) output for local and remote F9 information.
- `src/listing.rs`: bounded asynchronous directory loading and cancellation.
- `src/find.rs`, `src/find_view.rs`: bounded local/SFTP recursive glob scans and result-view lifecycle.
- `src/remote.rs`, `src/remote_actions.rs`: OpenSSH/SFTP jobs and pane orchestration.
- `src/connections.rs`, `src/preview.rs`: recent targets, completion, and bounded remote previews.
- `src/bookmarks.rs`: persistent a–z directory bookmarks, isolated locally and by resolved SSH user/host.
- `src/archive.rs`, `src/compress.rs`: headless local and SSH archive jobs and the compression dialog.
- `src/tree.rs`, `src/config.rs`: MCD navigation and viewer configuration.
- `shell/vimdir.sh`: Bash/Zsh integration for cwd handoff and suspend/resume.
- `tests/shell_cd.rs`: executable PTY tests; `tests/slow_directory.c`: slow-read simulation.
- `tests/support/recursive_find.rs`: recursive-find PTY cases shared with the SSH runner.
- `dos/` and `linm/`: reference implementations, not build dependencies. Preserve their licensing.

## Build, Test, and Development Commands

- `cargo build --release --locked`: build `target/release/vimdir`.
- `cargo run --locked -- [DIRECTORY]`: launch in an interactive terminal.
- `source shell/vimdir.sh`: enable shell cwd integration; set `VIMDIR_BIN="$PWD/target/release/vimdir"` for development.
- `cargo fmt --check`: check formatting.
- `cargo clippy --locked --all-targets -- -D warnings`: lint all targets.
- `cargo test --locked -- --test-threads=1`: run unit/PTY tests without concurrent per-user temporary-fixture removal races.

## Vimdir releases

Run `./scripts/release.sh` from the source checkout. The script builds the locked
release binary for the current Linux Rust host and writes
`target/dist/vimdir-<version>-<rust-target>.tar.gz`. Pass an output directory as
the first argument to write elsewhere.

The version starts with the build machine's local date (`YYYY.mm.dd`). For the
same target, keep earlier archives in the output directory so subsequent builds
that day get `-rev2`, `-rev3`, and so on. The script preserves existing archives.

The archive extracts into one folder named after the archive without `.tar.gz`.
That folder contains `bin/vimdir` and
`share/vimdir/{vimdir.sh,README.md,README.ko.md,INSTALL.md,INSTALL.ko.md,config.example.yaml,LICENSE,imgs/vimdir.png}`. Use
`--strip-components=1` to extract its contents into the install prefix. The
default install location is `~/.local`. Add the prefix's `bin/` to `PATH` and
source its `share/vimdir/vimdir.sh`. To smoke-test a release, use a temporary
install prefix and run `vimdir --help` in Bash and Zsh. See the
[README](README.md#install-a-release) for shell startup setup.

Run `./scripts/release-deb.sh [OUTPUT_DIRECTORY]` for a Debian package. It
builds for the current GNU/Linux Rust host and defaults to `target/dist/`.
The package installs `/usr/bin/vimdir` and `/usr/share/vimdir/vimdir.sh`.
See the [README](README.md#build-a-debian-package) for build dependencies and
compatibility guidance.

## Coding Style & Naming Conventions

Use four-space indentation and `rustfmt.toml`. Use `snake_case` functions/modules, `PascalCase` types, and `SCREAMING_SNAKE_CASE` constants. Prefer early returns, focused modules, and contextual errors. Preserve logical paths, modal keys, bounded listings, and destructive-action confirmations. Log filesystem paths through `files::trace`.

Browser listings use terminal-default foreground/background and shared `file_colors` LS_COLORS rules across local, SSH, recursive find, and destination browsers. Use terminal palette colors rather than RGB defaults there; keep dialog/menu/status palettes separate.

MCD inherits the opening browser's hidden-files setting, including destination trees. Filter hidden directories on every branch load/reload, but retain the ancestors needed to display its starting directory. Never traverse directory symlinks.

Use the shared `draw_text_input` renderer for active text-edit fields, including nested search fields, so the terminal cursor tracks the actual insertion point. Keep scrolling aligned to grapheme boundaries for wide/combining Unicode text. Hide the text cursor on buttons, selectors, confirmations, and other read-only surfaces. Verify cursor visibility and position through PTY state when changing dialog rendering.

Recursive find uses `:fd GLOB`; its F12 entry prefills the colon field with `fd `. Keep it separate from ordinary `/` search and the F9 destination browser. Display relative paths but retain absolute operation paths. Never descend into directory symlinks. Keep queues, hit/error retention, traversal depth, and path lengths bounded; label canceled/capped/error results explicitly. Use one menu command list for rendering and dispatch when availability depends on the result view. Block marking and file actions during scans; reject overlapping source selections and duplicate/existing copy/move targets before mutations. Rename hits within their own parent directories and preserve original directory state when leaving results.

Rust runtime temporary files and fixtures use `files::temp_dir()`: `/tmp/vimdir-{UID}/` by default, or `$TMPDIR/vimdir-{UID}/`. Shell, PTY, and Python drivers use the binary's `--print-temp-dir` helper to share validation rather than reimplement it. Require an absolute base and a user-owned directory with mode `0700`; reject symlinks and unsafe existing paths. Keep archive staging on the destination filesystem for atomic publication. Inspect the scoped directory in cleanup tests and prove resources existed before checking removal. Logs persist after exit; do not add automatic deletion or migration without an explicit request. Rebuild the binary and re-source the wrapper when changing their shared interface.

When adding, removing, or changing user-facing functionality, update the F12 menu in `src/menu.rs` in the same change. Keep its labels, bindings, and local/remote availability in sync with the actual handlers, and update help in `src/ui.rs` and `README.md`. Audit repeated bindings in mode-specific help, especially SFTP and F9, rather than only the main key table. Removed functionality must lose both its shortcut and menu entry. Add or adjust regression coverage with user approval.

Never bind F11 in Vimdir. Many terminal emulators use it to toggle full screen.

## Testing Guidelines

Recommend tests and obtain user acceptance before writing them. Use descriptive behavior-based `#[test]` names. PTY tests use `vt100`; verify independent filesystem/process state, include negative controls, and clean fixtures. Run focused checks before broader checks.

Tests need Bash, Zsh, GIO, less, gzip, a C compiler, tar, zstd, zip, unzip, and 7z. Cross-filesystem tests need distinct filesystems (`VIMDIR_CROSS_FS_TEST_DIR`). Opt-in `tests/sftp_localhost.py` uses passwordless localhost SSH with rsync/gzip; `tests/sftp_e2e.py` manages isolated sshd through PM2. Keep fixtures disposable and HOME/XDG state isolated.

## Commit & Pull Request Guidelines

Use `jj`; run `jj fix src tests` before committing. Write concise imperative subjects. Ask about intermediate commits for substantial work; never push or move main/master bookmarks without instruction.

Give each parallel agent a separate `jj workspace` for tracked edits. Run `jj fix` and commit in the agent workspace, then rebase the committed changes into the default workspace’s history while preserving pending edits.

PRs should explain behavior, validation, and runtime requirements; link issues and include useful terminal captures.

## Configuration & External Programs

Viewers use `$XDG_CONFIG_HOME/vimdir/config.yaml` (`~/.config` fallback); see `config.example.yaml`. Commands are argument lists; pipelines require an explicit shell. Reject unknown keys. Successful targets persist under `$XDG_STATE_HOME/vimdir/connections.yaml` (`~/.local/state` fallback). Never inspect private SSH files; OpenSSH consumes authentication settings. External tools are runtime dependencies. Preserve sources on failures; never replace trash with permanent deletion.

Directory bookmarks persist under the same state root in `vimdir/bookmarks.yaml`; use atomic writes and the narrow process lock. Preserve separate local and resolved SSH `(user, host)` sets, logical paths, and bookmark access inside F9. `m` lists slots to save a folder, `'` lists saved folders to jump, and Move uses `M`/F6/Alt+M.

Initial copy/move destination dialogs show occupied bookmarks only. Tab/Shift+Tab cycles the text field and bookmark rows without replacing typed text; Enter uses the focused destination. Load bookmarks from the destination scope: SSH user/host for uploads, local for downloads, active pane for moves. Keep SSH transfer confirmation after destination selection.

Dim empty bookmark slots while preserving the selected-slot highlight. All a–z letters, including j/k/q, remain selectable bookmark names; use arrows/page keys/Home/End for list navigation. Delete in either list removes only the highlighted bookmark from the active scope; it must never delete the referenced folder. Keep the list open and its cursor valid after removal, including when the last bookmark is deleted.
