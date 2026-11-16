# Repository Guidelines

## Project Structure & Module Organization

Vimdir is a Linux terminal file manager written in Rust 2024 using Crossterm and Ratatui.

- `src/app.rs`: application state, modal input, and command dispatch.
- `src/ui.rs`: terminal rendering and help text.
- `src/files.rs`: filesystem operations and operation logging.
- `src/listing.rs`: asynchronous directory loading and cancellation.
- `src/tree.rs`, `src/compress.rs`, `src/config.rs`: MCD navigation, archive creation, and viewer configuration.
- `shell/vimdir.sh`: Bash/Zsh integration for cwd handoff and suspend/resume.
- `tests/shell_cd.rs`: integration tests driving the executable through a PTY; `tests/slow_directory.c` simulates slow reads.
- `dos/` and `linm/`: reference implementations, not build dependencies. Preserve their licensing.

## Build, Test, and Development Commands

- `cargo build --release --locked`: build `target/release/vimdir`.
- `cargo run --locked -- [DIRECTORY]`: launch in an interactive terminal.
- `source shell/vimdir.sh`: enable shell cwd integration; set `VIMDIR_BIN="$PWD/target/release/vimdir"` for development.
- `cargo fmt --check`: check formatting.
- `cargo clippy --locked --all-targets -- -D warnings`: lint all targets.
- `cargo test --locked`: run unit and terminal integration tests.

## Coding Style & Naming Conventions

Use four-space indentation and repository `rustfmt.toml` settings. Follow Rust conventions: `snake_case` functions/modules, `PascalCase` types, and `SCREAMING_SNAKE_CASE` constants. Prefer early returns, small focused modules, and contextual errors. Preserve logical symlink paths, modal key separation, bounded directory listings, and explicit confirmation for destructive actions. Log filesystem paths through `files::trace`.

## Testing Guidelines

Recommend proposed tests and obtain user acceptance before writing them. Use descriptive behavior-based `#[test]` names. Terminal tests use `vt100` and must verify independent filesystem/process state, include negative controls, and clean up fixtures. Run focused tests first, then appropriate broader checks.

The suite needs Bash, Zsh, GIO, less, a C compiler, and Ark with archive backends plus `tar`, `zstd`, and `7z`. Cross-filesystem tests require distinct filesystems; configure `VIMDIR_CROSS_FS_TEST_DIR` when necessary. See README for details.

## Commit & Pull Request Guidelines

Use `jj`. Run `jj fix src tests` before committing. Recent subjects use concise imperative descriptions, such as “Focus archive format first in compression dialog.” Ask about intermediate commits for substantial work; never push or move main/master bookmarks without instruction.

PR descriptions should explain the resulting behavior, validation, and runtime requirements. Link relevant issues and include terminal captures when they clarify UI changes.

## Configuration & External Programs

Viewer associations live in `$XDG_CONFIG_HOME/vimdir/config.yaml`, falling back to `~/.config/vimdir/config.yaml`; see `config.example.yaml`. Reject unknown configuration keys. External tools are runtime dependencies. Preserve source files on failures and never silently replace trash with permanent deletion.
