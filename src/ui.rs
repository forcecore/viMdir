use crate::app::{App, DeleteAction, DirectoryPicker, Modal, PickerFocus, TreePurpose};
use crate::bookmarks::{Dialog as BookmarkDialog, Purpose as BookmarkPurpose};
use crate::compress::{Compression, FORMATS, Focus as CompressionFocus};
use crate::remote::{Direction, Overwrite, OverwriteChoice, SyncDialog, Transfer};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
};

const BLUE: Color = Color::Rgb(0, 0, 128);
const CYAN: Color = Color::Rgb(0, 170, 170);
const WHITE: Color = Color::Rgb(220, 220, 220);
const REMOTE_BACKGROUND: Color = Color::Rgb(48, 24, 64);
const REMOTE_ACCENT: Color = Color::Rgb(255, 200, 110);

pub const HELP: &str = "vimdir · Modal Rust edition

FILE BROWSER COLORS
  Background / text   Terminal defaults; follows your terminal theme
  File colors         LS_COLORS, as used by ls --color; standard types if unset
  Listings            Same colors locally, over SSH, in find and F9 browsing
  Dangling symlinks   LS_COLORS or color when set, otherwise ln
  Cursor / marks      Reverse video cursor; marked entries have * and bold text

NORMAL / VISUAL
  hjkl / arrows       Move cursor (h/l move between file columns)
  Enter               Enter directory or view file
  Backspace           Parent directory
  ~ or |              Home directory
  \\                   Root directory
  gg / G              First / last entry
  Ctrl+D / Ctrl+U     Half-page down / up
  PgUp/PgDn           Full-page down / up
  H / L               Back / forward directory history
  /                   Search mode: case-insensitive filename substring
  n / N               Next / previous match; wrap around
  Space               Mark/unmark current entry and advance
  v                   Start/end range selection; motions extend it
  *                   Invert selection
  Ctrl+A / Alt+U      Select all if unmarked; otherwise clear all marks
  + / -               Select/deselect by wildcard
  Esc                 Normal: clear marks and search; Visual: finish, keep marks

FILES AND COMMANDS
  c / Insert / Alt+C  Copy current/marked entries
  C (Shift+C)         Compress current/marked files or folders
  M / F6 / Alt+M      Move current/marked entries
  m                   List a-z bookmark slots; choose a letter to save this folder
  '                   List saved folders; choose a letter to jump
  r / F2 / Alt+R      Rename current entry
  x                   Confirm extraction here (default No)
  d / Delete / F8     Move current/marked entries to trash
  D / Shift+Delete    Permanently delete, with explicit confirmation
  F3 / Alt+V          View by extension config, or $PAGER / less
  F4                  Edit with $EDITOR (executable path), or vi
  F5 / Ctrl+R         Refresh
  F7                  Create directory
  F9                  File metadata plus file(1) description when available
  F10                 MCD tree
  F12                 Command menu for the active local or remote pane
  !                   Run shell command; final cwd returns to vimdir
                      Try fd '\\.rs$' or find . -name '*.rs' in the ! dialog
                      Output streams live. Ctrl+C stops and keeps partial hits
  :                   vimdir commands: cd [PATH], mkdir NAME, fd GLOB, ssh DEST, rsync, q
  q / :q              Close remote if connected; otherwise exit to shell*
  Ctrl+Q / Alt+X      Exit vimdir to the local directory*
  Ctrl+Z              Suspend; use shell fg to resume
  . / Ctrl+H / Alt+Z  Toggle hidden files
  Alt+1/2             Local column count; disabled in SFTP mode
  Alt+N/E/S/T         Sort by name/extension/size/modified
  Alt+-              Reverse sort within each group
  Directory listings Directories and symlinks sort together before other entries

COMMAND MENU
  Up/Down or j/k      Move through available commands; wrap at either end
  PgUp/PgDn           Move a page; the menu scrolls to keep the cursor visible
  Home/End or g/G     First / last command
  Enter               Run the highlighted command with its usual confirmations
  Esc / F12           Close the menu
  SSH/SFTP            Connect, or disconnect/switch pane/rsync when connected
  Availability        Local-only actions are omitted on the remote pane

YES/NO CONFIRMATIONS
  h/l or Left/Right   Toggle Yes/No; Tab/Shift+Tab also toggle
  Y / N               Select Yes / No; Enter accepts; Esc cancels
                      Text-input dialogs keep h/l as text

BOOKMARKS
  m, then a-z         Save the current folder; the list shows occupied/empty slots
  ', then a-z         Jump to a saved folder; arrows and Enter also choose a slot
  Delete              Remove the highlighted bookmark in either list
  Empty slots         Dimmed; selected slots stay highlighted
  Esc                 Close the bookmark list without saving or jumping
  Storage             Local marks and each SSH (user, host) pair are separate
                      SSH aliases resolving to the same user/host share marks
  F9 browser          m and ' also work inside copy/move destination selection
  Persistence         $XDG_STATE_HOME/vimdir/bookmarks.yaml (~/.local/state fallback)

SEARCH
  Type                Find matching filename; capped directories show results
  Enter               Accept and return to Normal mode
  Esc                 Restore previous cursor and search; keep marks
  Backspace           Delete a character or cancel search if query is empty
  Ctrl+U              Clear query
  LIMIT 5000          / scans whole directory; refine to narrow results
  Loading spinner     - \\ | / in status bar; Esc cancels pending read

RECURSIVE FIND (local / SSH)
  :fd GLOB            Find beneath the active directory; no external fd needed
  F12 Recursive find  Open colon input with fd already typed
  Globs               Ignore case; *, ?, [a-z], [!a-z], backslash escapes
                      No slash: filename at any depth; slash: relative path
                      src/**/*.rs includes src/main.rs and deeper matches
  Results             One column of relative paths; h/l or Left/Right scroll
  Enter / F3          Reveal in containing folder / preview without leaving find
  While scanning      Browse only; Esc stops and retains partial results
  After scanning      Normal marking and pane-supported file actions
  Copy/Move           Flatten into destination; reject duplicate/existing targets
  Overlapping marks   Unmark a directory or its selected descendants first
  Rename              Change the filename within the hit's parent folder
  Esc                 Clear marks/search first, then restore the directory view
  F5                  Rescan; successful mutations also refresh results
  Hidden / links      Respect hidden setting; never descend into symlink folders
  Completeness        LIMIT 5000 / stopped / errors mean partial results
  No hits             Completed empty searches show a warning with one OK button
                      Enter, Space, or Esc closes find and restores the directory
  F12 Find errors     Show failed paths; details also appear in the operation log
  Bounds              512 levels, 4096-byte paths; no gitignore filtering
  F9 chooser          Recursive find is not available inside destination browsing

SHELL FINDERS (local)
  ! then Enter        Run fd, fdfind, or find with your usual options
                      Printed paths open in the same view as :fd results
  Ctrl+C              Stop the command and open the paths collected so far
  F5                  Refresh captured paths and remove missing entries

INPUT
  Text cursor         Visible in the active edit field, including search fields
                      Long input scrolls to keep the insertion point visible
  Enter               Accept input
  Esc                 Cancel input
  Ctrl+U / Backspace  Clear / edit text
  Copy/Move bookmarks Tab/Shift+Tab cycles text and saved destination folders
                      Up/Down selects a bookmark; Enter uses focused destination
                      Uploads show SSH destination marks; downloads local marks
                      SSH copies ask for confirmation and prompt on file conflicts
  ! shell: $@         Marked paths, or highlighted entry if none marked
  ! shell: $1         First path; no quotes needed (literal vimdir macros)
  ! shell: $#         Number of supplied paths; do not quote $@ or $1 macros
  F9                 Destination browser for local Copy/Move or remote Move
  F10 local Copy/Move Choose destination with MCD; Enter fills field
                      Esc in MCD returns to the unchanged field

DESTINATION BROWSER (F9 in Copy/Move)
  Uses Normal-mode navigation, / search, n/N, . / Ctrl+H hidden, H/L history
  m / '               Save/list folder bookmarks in the destination browser
  Enter               Open highlighted folder; files never open
  F9                  Fill destination field with current directory
  Tab / Shift+Tab     Focus Use directory / Cancel / file list
  Enter on a button   Accept that button
  Esc / q             Return to the unchanged destination field
  Empty search        Backspace cancels the query and returns to the file list
  Rename, view, refresh, mkdir, shell, and file actions are disabled

MCD
  hjkl / arrows       Move up/down, collapse/parent, expand/child
  /                   Search expanded branches; Enter accepts search
  n / N / Space       Next / previous / next search match
  Enter               Choose directory (after leaving Search mode)
  Esc                 Cancel tree or its search mode
  Empty search        Backspace cancels the query and returns to the tree
  F2 / F5             Reload selected branch
  Home/End, gg/G      First / last directory
  Hidden directories  Follow browser setting; current path remains reachable
  Directory symlinks  Excluded to prevent cycles

COMPRESSION (C)
  Formats             .tar.zst, .zip, .tar.gz, .7z, .gz; format starts focused
  .gz                 One regular file; choose .tar.gz for multiple files or folders
  Up/Down             Move between format, editable name, and buttons
  Left/Right          Change format, or choose OK/Cancel on the button row
  Tab / Shift+Tab     Move between fields and buttons
  Ctrl+U / Backspace  Clear / edit name; combined output filename is shown
  Name field          Text cursor appears while the archive name is focused
  Enter / Esc         Create archive (unless on Cancel) / cancel
  After success       Clear marks in the active pane

FILE VIEWING
  F3 / Enter          Use configured extension viewer, or $PAGER / less
  Viewer controls     Use the pager's own keys; q exits less
  On pager exit       Return immediately, preserving cursor and marks
  LESSOPEN/lesspipe    Optional external format previews
  Config              $XDG_CONFIG_HOME/vimdir/config.yaml
  Config fallback     ~/.config/vimdir/config.yaml; restart after editing
  Viewer commands     Executable/argument lists; $path is a separate argument
  Pipelines           Invoke sh -c explicitly; see config.example.yaml

HELP (F1 / menu Help)
  $PAGER / less       Full help in your pager; quit to return immediately
  less keys           / search, n/N next/previous match, q return

INTERNAL INFORMATION / ERRORS
  j/k / arrows        Scroll; PgUp/PgDn; g/G first/last line
  Esc / q / F3        Close dialog

* Source shell/vimdir.sh for parent-shell directory integration.
Existing destinations are never overwritten. Trash uses GIO and never
falls back to permanent deletion. Copy/move failures can leave partial
work; inspect the error and operation log. Cross-filesystem moves ask
before copying and removing sources; Y then Enter approves, Esc cancels.
EXTRACTION (x)
  One top-level item  Extract directly beside the archive
  Multiple items      Extract into a folder named after the archive
  Archive tools       tar, zstd, zip/unzip, 7z, gzip as needed by format
  Esc during job      Stop before publishing the current output
SFTP
  :ssh DEST [DIR]     Connect directly; quote remote folders containing spaces
  :ssh                Open the connection prompt; failures remain editable there
  s                   Connect: SSH alias [remote directory]; confirm disconnect when connected
  Connection prompt   Up/Down recall history; Tab/Shift+Tab complete a prefix
                      During completion, Down/Up cycle the same matches
  Connection editing  Left/Right, Home/End, Backspace/Delete; Ctrl+U clears
  Connection errors   Keep the input editable; correct it and press Enter again
  Connection history  Last 50 successful targets; no passwords/keys saved
  History file        $XDG_STATE_HOME/vimdir/connections.yaml
  History fallback    ~/.local/state/vimdir/connections.yaml; remove to clear
  Completion source   Saved targets including paths; Enter still required
  Tab                 Switch Local / Remote focus; each side keeps its marks
  Pane cursors        Bright cyan: focused; muted gray: unfocused (both kept)
  c                   Choose copy destination, then confirm transfer
  Regular file copy   Local OpenSSH scp in SFTP mode (OpenSSH 9.0+)
  Over write file     Yes/No applies to this file. All/None applies to remaining conflicts.
                      Left/Right or Tab selects. Enter applies. Esc cancels the transfer.
  Destination marks   Upload: SSH user/host bookmarks; download: local bookmarks
  r / M / F7          Rename / move within the active side / mkdir
  m / '               Save/jump folder bookmarks for this SSH user/host
  F9 in remote Move   Browse an existing remote destination; bookmarks supported
  F12                 List commands available on the active pane
  D                   Confirm permanent removal; remote trash is unavailable
  R / :rsync          Open the sync dialog for the highlighted folder in each pane
  Rsync defaults      -a -u -z on; --delete-delay off; Cancel selected
  Rsync dialog        Up/Down or Tab: field; Space/Left/Right: toggle
  Preview             rsync dry run; Enter returns to the unchanged dialog
  Copy progress       Current item and bytes from completed files
  Transfer            Esc cancels; partial work can remain
  SSH                 Uses OpenSSH config, keys, agent, host aliases and jump hosts
  Remote preview      F3 / Enter: strictly less than 10,000,000 bytes (10 MB)
  Preview tools       gzip locally/remotely, plus remote SSH shell access
  Preview cleanup     Temporary copy removed after viewer exits; edits not uploaded
  C / x               Compress / extract on the server with its command-line tools
  Remote limitations  Edit, interactive shell commands and MCD are local only
  Remote F9 Info      Uses file on the server when available; no download
                      Metadata remains visible if file or shell access fails

TEMPORARY FILES AND LOGS
  Default directory   /tmp/vimdir-{UID}/; private to your user (mode 0700)
  TMPDIR override     $TMPDIR/vimdir-{UID}/; unsafe directory paths are rejected
  Session logs        Created on first enabled event; retained after exit
  Logging config      logging.errors: true by default; feature diagnostics off
  Feature switches    ssh, files, navigation, archives, viewers, bookmarks, app
                      Set a feature to true for diagnostics; errors are independent
  Disable all logs    logging.errors: false; leave every feature false
  Log path            Shown in error details when relevant and printed on exit
  Transient files     Help, remote previews, SSH controls, shell cwd handoffs
                      Cleaned on normal completion; a crash can leave files
  Archive staging     Beside the destination for atomic publication
  After upgrading     Rebuild/reinstall the binary and re-source shell/vimdir.sh

FTP and DOS execution are not implemented. F11 has no binding.";

fn base() -> Style {
    Style::default().fg(WHITE).bg(BLUE)
}
fn bar() -> Style {
    Style::default().fg(Color::Black).bg(CYAN)
}

fn draw_text_input(frame: &mut Frame, area: Rect, text: &str, cursor_byte: usize, style: Style) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let cursor_width = Line::from(&text[..cursor_byte]).width();
    let required_scroll = cursor_width.saturating_sub(area.width.saturating_sub(1) as usize);
    let line = Line::from(text);
    let mut scroll = 0;
    // Paragraph keeps a wide grapheme when an offset cuts through it. Advance
    // to its end so the displayed text and the cursor use the same offset.
    for grapheme in line.styled_graphemes(style) {
        if scroll >= required_scroll {
            break;
        }
        scroll += Line::from(grapheme.symbol).width();
    }
    let scroll = scroll.min(u16::MAX as usize) as u16;
    frame.render_widget(Paragraph::new(text).style(style).scroll((0, scroll)), area);
    frame.set_cursor_position((
        area.x + (cursor_width.saturating_sub(scroll as usize) as u16).min(area.width - 1),
        area.y,
    ));
}

fn active_cursor() -> Style {
    crate::file_colors::base().add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

fn remote_base() -> Style {
    Style::default().fg(WHITE).bg(REMOTE_BACKGROUND)
}

fn remote_accent() -> Style {
    remote_base().fg(REMOTE_ACCENT).add_modifier(Modifier::BOLD)
}

fn remote_focus() -> Style {
    Style::default()
        .fg(REMOTE_BACKGROUND)
        .bg(REMOTE_ACCENT)
        .add_modifier(Modifier::BOLD)
}

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    frame.render_widget(Block::default().style(base()), area);
    if area.width < 32 || area.height < 10 {
        frame.render_widget(
            Paragraph::new("Resize terminal to at least 32 × 10").style(base()),
            area,
        );
        return;
    }
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(format!(
            " vimdir  [{}]   F1 Help   / Search   : Commands   ! Shell   q {}",
            app.mode_label(),
            if app.peer.is_some() {
                "Close remote"
            } else {
                "Exit"
            },
        ))
        .style(bar().add_modifier(Modifier::BOLD)),
        parts[0],
    );
    let path = if let Some(view) = &app.recursive {
        format!(
            " Find {} under {}{}",
            view.label().escape_debug(),
            app.remote
                .as_ref()
                .map(|remote| format!("{}:", remote.host))
                .unwrap_or_default(),
            app.cwd.display()
        )
    } else {
        format!(
            " Path {}{}  {}",
            app.remote
                .as_ref()
                .map(|remote| format!("{}:", remote.host))
                .unwrap_or_default(),
            app.cwd.display(),
            if app.search.is_empty() {
                String::new()
            } else {
                format!("Find: {}", app.search)
            }
        )
    };
    frame.render_widget(
        Paragraph::new(path).style(base().fg(Color::Yellow)),
        parts[1],
    );
    if let Some(mut peer) = app.peer.take() {
        let inactive_cursor = crate::file_colors::base().add_modifier(Modifier::UNDERLINED);
        let panes = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(parts[2]);
        let labels = (format!("> {}", app.endpoint_label()), peer.endpoint_label());
        if app.remote.is_some() {
            draw_side(frame, panes[0], &mut peer, &labels.1, inactive_cursor);
            draw_side(frame, panes[1], app, &labels.0, active_cursor());
        } else {
            draw_side(frame, panes[0], app, &labels.0, active_cursor());
            draw_side(frame, panes[1], &mut peer, &labels.1, inactive_cursor);
        }
        app.peer = Some(peer);
    } else {
        draw_entries(frame, parts[2], app, active_cursor());
    }
    let files = app.entries.iter().filter(|e| !e.directory).count();
    let dirs = app
        .entries
        .iter()
        .filter(|e| e.directory && !e.parent)
        .count();
    let total_bytes: u64 = app
        .entries
        .iter()
        .filter(|e| !e.directory)
        .map(|e| e.size_bytes)
        .sum();
    let summary = format!(
        " {files} File  {dirs} Dir  {}  | {} marked | {:?} {} | Hidden:{}",
        size(total_bytes),
        app.selected.len(),
        app.sort,
        if app.reverse { "↓" } else { "↑" },
        if app.hidden { "on" } else { "off" }
    );
    frame.render_widget(
        Paragraph::new(summary).style(base().fg(Color::Yellow)),
        parts[3],
    );
    let status = app
        .entries
        .get(app.cursor)
        .map(|e| format!("{} · {}", app.status_line(), e.name))
        .unwrap_or_else(|| app.status_line());
    let status = if matches!(app.modal, Some(Modal::Search { .. })) {
        format!("/{}  · {}", app.search, app.status_line())
    } else {
        status
    };
    if matches!(app.modal, Some(Modal::Search { .. })) {
        draw_text_input(
            frame,
            parts[4],
            &status,
            app.search.len() + 1,
            base().fg(Color::Yellow),
        );
    } else {
        frame.render_widget(
            Paragraph::new(status).style(base().fg(Color::Yellow)),
            parts[4],
        );
    }
    let key_style = Style::default().fg(Color::Reset).bg(Color::Reset);
    let shortcuts = [
        ("F1", "Help"),
        ("F2", "Rename"),
        ("F3", "View"),
        ("F4", "Edit"),
        ("F5", "Refresh"),
        ("F6", "Move"),
        ("F7", "Mkdir"),
        ("F8", "Trash"),
        ("F9", "Info"),
        ("F10", "MCD"),
        ("F12", "Menu"),
    ];
    let spans: Vec<_> = shortcuts
        .into_iter()
        .flat_map(|(key, label)| {
            [
                Span::styled(key, key_style),
                Span::styled(format!("{label} "), bar()),
            ]
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(spans)).style(bar()), parts[5]);
    let remote_host = app
        .remote
        .as_ref()
        .or_else(|| app.peer.as_ref().and_then(|peer| peer.remote.as_ref()))
        .map(|remote| remote.host.clone())
        .unwrap_or_default();
    let menu_context = app.menu_context();
    let menu_commands = app.menu_commands();
    let endpoint_label = app.endpoint_label();
    if let Some(modal) = &mut app.modal {
        match modal {
            Modal::FindNoHits => {
                let popup = centered(area, area.width.saturating_sub(4).min(60), 7);
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(" Recursive find warning ")
                    .style(base())
                    .border_style(base().fg(Color::Yellow));
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let rows = Layout::vertical([
                    Constraint::Length(2),
                    Constraint::Length(1),
                    Constraint::Min(0),
                ])
                .split(inner);
                frame.render_widget(
                    Paragraph::new("No hits found.")
                        .style(base().fg(Color::Yellow))
                        .alignment(ratatui::layout::Alignment::Center),
                    rows[0],
                );
                frame.render_widget(
                    Paragraph::new(Line::styled(" [ OK ] ", bar()))
                        .alignment(ratatui::layout::Alignment::Center),
                    rows[1],
                );
            }
            Modal::Bookmark(dialog) => draw_bookmarks(frame, area, dialog, &app.cwd),
            Modal::Connect(prompt) => draw_connection_prompt(frame, prompt),
            Modal::CloseRemote { confirm } => {
                let popup = centered(area, area.width.saturating_sub(4).min(76), 8);
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(" Close remote? ")
                    .style(remote_base())
                    .border_style(remote_accent());
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let rows = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(2),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                frame.render_widget(
                    Paragraph::new(format!("Close remote connection to {remote_host}?"))
                        .style(remote_accent()),
                    rows[0],
                );
                frame.render_widget(
                    Paragraph::new("Return to local browsing. Local cursor and marks are kept.")
                        .style(remote_base())
                        .wrap(ratatui::widgets::Wrap { trim: false }),
                    rows[1],
                );
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            " [ Yes ] ",
                            if *confirm {
                                remote_focus()
                            } else {
                                remote_base()
                            },
                        ),
                        Span::styled(
                            " [ No ] ",
                            if *confirm {
                                remote_base()
                            } else {
                                remote_focus()
                            },
                        ),
                    ])),
                    rows[2],
                );
                frame.render_widget(
                    Paragraph::new("Y/N or h/l/←→/Tab: choose · Enter: accept · Esc: cancel")
                        .style(remote_accent()),
                    rows[3],
                );
            }
            Modal::Transfer(transfer) => draw_transfer(frame, area, transfer, &remote_host),
            Modal::Overwrite(prompt) => draw_overwrite(frame, area, prompt),
            Modal::Sync(dialog) => draw_sync(frame, area, dialog, &remote_host),
            Modal::Compress(dialog) => draw_compression(frame, area, dialog),
            Modal::Extract { targets, confirm } => {
                let height = (targets.len().min(8) as u16 + 8).min(area.height.saturating_sub(2));
                let popup = centered(area, area.width.saturating_sub(4).min(90), height);
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(" Extract confirmation ")
                    .title_bottom(" Y/N or h/l/←→/Tab choose · Enter accept · Esc cancel ")
                    .style(base());
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let regions = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                frame.render_widget(
                    Paragraph::new(format!(
                        "Extract {} {}?",
                        targets.len(),
                        if targets.len() == 1 {
                            "archive"
                        } else {
                            "archives"
                        }
                    ))
                    .style(base().fg(Color::Yellow)),
                    regions[0],
                );
                frame.render_widget(
                    Paragraph::new(if targets.len() == 1 {
                        "Input archive:"
                    } else {
                        "Input archives:"
                    })
                    .style(base().fg(Color::Yellow)),
                    regions[1],
                );
                let visible = regions[2].height as usize;
                let count = if targets.len() > visible {
                    visible.saturating_sub(1)
                } else {
                    visible
                };
                let mut names: Vec<_> = targets
                    .iter()
                    .take(count)
                    .map(|path| {
                        Line::from(format!(
                            "  {}",
                            path.file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                        ))
                    })
                    .collect();
                if count < targets.len() {
                    names.push(Line::from(format!(
                        "  … and {} more",
                        targets.len() - count
                    )));
                }
                frame.render_widget(Paragraph::new(names).style(base()), regions[2]);
                let parent = targets[0].parent();
                let destination = if let Some(parent) = parent
                    && targets.iter().all(|path| path.parent() == Some(parent))
                {
                    parent.join("").display().to_string()
                } else {
                    "each archive's own directory".into()
                };
                frame.render_widget(
                    Paragraph::new(format!("Extract into: {destination}"))
                        .style(base().fg(Color::Yellow)),
                    regions[3],
                );
                let buttons = Line::from(vec![
                    Span::styled(
                        " [ Yes ] ",
                        if *confirm {
                            bar().add_modifier(Modifier::BOLD)
                        } else {
                            base()
                        },
                    ),
                    Span::styled(
                        " [ No ] ",
                        if *confirm {
                            base()
                        } else {
                            bar().add_modifier(Modifier::BOLD)
                        },
                    ),
                ]);
                frame.render_widget(Paragraph::new(buttons).style(base()), regions[4]);
            }
            Modal::CrossFilesystemMove {
                plan,
                input,
                confirm,
            } => {
                let popup = centered(
                    area,
                    area.width.saturating_sub(4).min(100),
                    area.height.saturating_sub(2).min(16),
                );
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(" Cross-filesystem move ")
                    .style(base());
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let sections = Layout::vertical([
                    Constraint::Length(2),
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                ])
                .split(inner);
                frame.render_widget(Paragraph::new("Copy across filesystems, then remove the sources.\nThis may take a long time.").style(base().fg(Color::Yellow)), sections[0]);
                frame.render_widget(
                    Paragraph::new(format!("Destination: {}", input.text)).style(base()),
                    sections[1],
                );
                let visible = sections[2].height as usize;
                let count = if plan.len() > visible {
                    visible.saturating_sub(1)
                } else {
                    plan.len()
                };
                let mut names: Vec<_> = plan
                    .iter()
                    .take(count)
                    .map(|(source, target)| {
                        Line::from(format!(
                            "{} → {}",
                            source
                                .file_name()
                                .unwrap_or(source.as_os_str())
                                .to_string_lossy(),
                            target
                                .file_name()
                                .unwrap_or(target.as_os_str())
                                .to_string_lossy()
                        ))
                    })
                    .collect();
                if count < plan.len() {
                    names.push(Line::from(format!(
                        "… and {} more entries",
                        plan.len() - count
                    )));
                }
                frame.render_widget(Paragraph::new(names).style(base()), sections[2]);
                let buttons = Line::from(vec![
                    Span::styled(
                        "[Yes, move]",
                        if *confirm {
                            bar().add_modifier(Modifier::BOLD)
                        } else {
                            base()
                        },
                    ),
                    Span::raw(" "),
                    Span::styled(
                        "[Cancel]",
                        if *confirm {
                            base()
                        } else {
                            bar().add_modifier(Modifier::BOLD)
                        },
                    ),
                ]);
                frame.render_widget(Paragraph::new(buttons).style(base()), sections[3]);
                frame.render_widget(
                    Paragraph::new("Y/N or h/l/←→/Tab choose · Enter accept · Esc cancel")
                        .style(base().fg(Color::Yellow)),
                    sections[4],
                );
            }
            Modal::DirectoryPicker(picker) => draw_directory_picker(frame, picker),
            Modal::Search { .. } => {}
            Modal::Delete {
                action,
                targets,
                confirm,
            } => {
                let height = (targets.len().min(8) as u16 + 7).min(area.height.saturating_sub(2));
                let popup = centered(area, area.width.saturating_sub(4).min(90), height);
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(match action {
                        DeleteAction::Trash => " Trash confirmation ",
                        DeleteAction::Permanent => " Permanent deletion ",
                    })
                    .style(base());
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let regions = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Min(1),
                    Constraint::Length(1),
                    Constraint::Length(2),
                ])
                .split(inner);
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} {} {}?",
                        match action {
                            DeleteAction::Trash => "Move to trash:",
                            DeleteAction::Permanent => "Permanently delete",
                        },
                        targets.len(),
                        if targets.len() == 1 {
                            "entry"
                        } else {
                            "entries"
                        }
                    ))
                    .style(base().fg(Color::Yellow)),
                    regions[0],
                );
                let visible = regions[1].height as usize;
                let count = if targets.len() > visible {
                    visible.saturating_sub(1)
                } else {
                    targets.len()
                };
                let mut names: Vec<_> = targets
                    .iter()
                    .take(count)
                    .map(|path| {
                        Line::from(format!(
                            "  {}",
                            path.file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                        ))
                    })
                    .collect();
                if count < targets.len() {
                    names.push(Line::from(format!(
                        "  … and {} more",
                        targets.len() - count
                    )));
                }
                frame.render_widget(Paragraph::new(names).style(base()), regions[1]);
                let buttons = Line::from(vec![
                    Span::styled(
                        " [ Yes ] ",
                        if *confirm {
                            bar().add_modifier(Modifier::BOLD)
                        } else {
                            base()
                        },
                    ),
                    Span::styled(
                        " [ Cancel ] ",
                        if *confirm {
                            base()
                        } else {
                            bar().add_modifier(Modifier::BOLD)
                        },
                    ),
                ]);
                frame.render_widget(Paragraph::new(buttons), regions[2]);
                frame.render_widget(Paragraph::new(match action {
                        DeleteAction::Trash => "Y/N or h/l/←→/Tab choose · Enter accept · Esc cancel\nRecoverable from your desktop trash. Directories include contents.",
                        DeleteAction::Permanent => "Y/N or h/l/←→/Tab choose · Enter accept · Esc cancel\nPermanent removal, including all directory contents.",
                    }).style(base().fg(Color::Yellow)), regions[3]);
            }
            Modal::Tree { tree, purpose } => draw_tree(frame, tree, purpose),
            Modal::Input(input) => {
                let hint_height = input.hint.lines().count().max(1) as u16;
                let bookmark_height = if input.bookmarks.is_empty() {
                    0
                } else {
                    input.bookmarks.len() as u16 + 1
                };
                let popup = centered(
                    area,
                    area.width.saturating_sub(8).min(100),
                    (6 + hint_height + bookmark_height).min(area.height.saturating_sub(2)),
                );
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(input.title.as_str())
                    .style(base().bg(Color::Rgb(0, 70, 110)));
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let rows = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Length(hint_height),
                    Constraint::Min(0),
                ])
                .split(inner);
                if input.bookmark_cursor.is_none() {
                    draw_text_input(frame, rows[0], &input.text, input.text.len(), base());
                } else {
                    frame.render_widget(Paragraph::new(input.text.as_str()).style(base()), rows[0]);
                }
                frame.render_widget(
                    Paragraph::new(input.error.as_str()).style(base().fg(Color::Yellow)),
                    rows[1],
                );
                frame.render_widget(
                    Paragraph::new("Enter: accept  Esc: cancel  Ctrl+U: clear")
                        .style(base().fg(Color::Yellow)),
                    rows[2],
                );
                frame.render_widget(
                    Paragraph::new(input.hint.as_str()).style(base().fg(Color::Yellow)),
                    rows[3],
                );
                if !input.bookmarks.is_empty() {
                    let sections = Layout::vertical([Constraint::Length(1), Constraint::Min(0)])
                        .split(rows[4]);
                    frame.render_widget(
                        Paragraph::new(
                            "Bookmarks · Tab/Shift+Tab: focus · ↑↓: select · Enter: use",
                        )
                        .style(base().fg(Color::Yellow)),
                        sections[0],
                    );
                    let start = input
                        .bookmark_cursor
                        .unwrap_or(0)
                        .saturating_sub((sections[1].height as usize).saturating_sub(1));
                    let lines: Vec<_> = input
                        .bookmarks
                        .iter()
                        .enumerate()
                        .skip(start)
                        .take(sections[1].height as usize)
                        .map(|(index, (letter, path))| {
                            Line::styled(
                                format!(" {letter}  {}", path.display().to_string().escape_debug()),
                                if input.bookmark_cursor == Some(index) {
                                    bar()
                                } else {
                                    base()
                                },
                            )
                        })
                        .collect();
                    frame.render_widget(Paragraph::new(lines), sections[1]);
                }
            }
            Modal::View {
                title,
                text,
                offset,
            } => {
                let popup = centered(
                    area,
                    area.width.saturating_sub(4),
                    text.lines()
                        .count()
                        .saturating_add(2)
                        .min(area.height.saturating_sub(2) as usize) as u16,
                );
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(title.as_str())
                    .title_bottom(" ↑↓ PgUp/PgDn · Esc closes ")
                    .style(base());
                frame.render_widget(
                    Paragraph::new(text.as_str())
                        .scroll((*offset, 0))
                        .block(block)
                        .style(base()),
                    popup,
                );
            }
            Modal::Menu { cursor } => {
                let commands = &menu_commands;
                let popup = centered(
                    area,
                    64.min(area.width),
                    (commands.len() as u16 + 2).min(area.height.saturating_sub(2)),
                );
                frame.render_widget(Clear, popup);
                let block = Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title(format!(
                        " Commands · {} · {}/{} ",
                        endpoint_label,
                        *cursor + 1,
                        commands.len()
                    ))
                    .title_bottom(" ↑↓/jk · PgUp/PgDn · Home/End · Enter · Esc ")
                    .style(base());
                let inner = block.inner(popup);
                frame.render_widget(block, popup);
                let start = cursor.saturating_sub(inner.height.saturating_sub(1) as usize);
                let lines: Vec<_> = commands
                    .iter()
                    .enumerate()
                    .skip(start)
                    .take(inner.height as usize)
                    .map(|(i, command)| {
                        let (name, keys) = command.label(menu_context);
                        Line::styled(
                            format!(" {name:<35} {keys}"),
                            if i == *cursor { bar() } else { base() },
                        )
                    })
                    .collect();
                frame.render_widget(Paragraph::new(lines), inner);
            }
        }
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1} KiB", bytes as f64 / 1024.0);
    }
    if bytes < 1024 * 1024 * 1024 {
        return format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0));
    }
    format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn draw_tree(frame: &mut Frame, tree: &crate::tree::Tree, purpose: &TreePurpose) {
    let area = frame.area();
    let popup = centered(
        area,
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(match purpose {
            TreePurpose::Navigate => " MCD · Directory tree ",
            TreePurpose::Destination(_) => " MCD · Choose destination ",
        })
        .style(base());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(
        Paragraph::new(tree.nodes[tree.cursor].path.display().to_string())
            .style(base().fg(Color::Yellow)),
        sections[0],
    );
    let height = sections[1].height.max(1) as usize;
    let start = tree.cursor / height * height;
    let end = (start + height).min(tree.nodes.len());
    let mut ancestors_last = Vec::new();
    let mut lines = Vec::new();
    for (index, node) in tree.nodes.iter().enumerate().take(end) {
        ancestors_last.truncate(node.depth);
        let last = tree.nodes[index + 1..]
            .iter()
            .find(|next| next.depth <= node.depth)
            .is_none_or(|next| next.depth < node.depth);
        if index >= start {
            let mut prefix = String::new();
            for ancestor_last in ancestors_last.iter().skip(1) {
                prefix.push_str(if *ancestor_last { "   " } else { "│  " });
            }
            if node.depth > 0 {
                prefix.push_str(if last { "└──" } else { "├──" });
            }
            let indent_limit = sections[1].width.saturating_sub(16) as usize;
            if prefix.chars().count() > indent_limit {
                prefix = format!(
                    "…{}",
                    prefix
                        .chars()
                        .rev()
                        .take(indent_limit.saturating_sub(1))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<String>()
                );
            }
            let label = format!(
                "{prefix}[{}] {}",
                if node.expanded { "−" } else { "+" },
                node.name()
            );
            lines.push(Line::styled(
                label,
                if index == tree.cursor {
                    bar().add_modifier(Modifier::BOLD)
                } else {
                    base().fg(Color::LightRed)
                },
            ));
        }
        ancestors_last.push(last);
    }
    frame.render_widget(Paragraph::new(lines).style(base()), sections[1]);
    let message = if !tree.message.is_empty() {
        tree.message.clone()
    } else if !tree.search.is_empty() {
        format!(
            "{} /{} · {}",
            if tree.searching() { "SEARCH" } else { "TREE" },
            tree.search,
            if tree.searching() {
                "Enter accepts · Esc cancels"
            } else {
                "n/N next/previous"
            }
        )
    } else {
        format!(
            "/ search · hjkl move · F2/F5 reload · Hidden:{}",
            if tree.hidden { "on" } else { "off" }
        )
    };
    if tree.searching() {
        let query = format!("SEARCH /{}", tree.search);
        let hint = if tree.message.is_empty() {
            "Enter accepts · Esc cancels"
        } else {
            &tree.message
        };
        let input = format!("{query} · {hint}");
        draw_text_input(
            frame,
            sections[2],
            &input,
            query.len(),
            base().fg(Color::Yellow),
        );
    } else {
        frame.render_widget(
            Paragraph::new(message).style(base().fg(Color::Yellow)),
            sections[2],
        );
    }
    frame.render_widget(
        Paragraph::new(match purpose {
            TreePurpose::Navigate => {
                " ↑↓ select  →/+ expand  ←/− collapse  Enter choose  Esc cancel "
            }
            TreePurpose::Destination(_) => " Enter: use directory  Esc: back to destination field ",
        })
        .style(bar()),
        sections[3],
    );
}

fn draw_entries(frame: &mut Frame, area: Rect, app: &mut App, cursor_style: Style) {
    frame.render_widget(Block::default().style(crate::file_colors::base()), area);
    if app.recursive.is_some() {
        draw_find_entries(frame, area, app, cursor_style);
        return;
    }
    let columns = app.columns.min((area.width as usize / 24).max(1));
    let regions =
        Layout::horizontal(vec![Constraint::Ratio(1, columns as u32); columns]).split(area);
    app.rows = area.height.saturating_sub(2).max(1) as usize;
    let page_size = app.rows * columns;
    let start = app.cursor / page_size * page_size;
    for (column, region) in regions.iter().enumerate() {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Plain)
            .border_style(crate::file_colors::base().fg(Color::Cyan))
            .title(if region.width >= 43 {
                " Name                    Size   Modified "
            } else {
                " Name                 Size "
            });
        let inner = block.inner(*region);
        frame.render_widget(block, *region);
        for row in 0..app.rows {
            let index = start + column * app.rows + row;
            let Some(entry) = app.entries.get(index) else {
                break;
            };
            let selected = app.selected.contains(&entry.path);
            let style = if index == app.cursor {
                cursor_style
            } else {
                let style = crate::file_colors::entry_style(entry);
                if selected {
                    style.add_modifier(Modifier::BOLD)
                } else {
                    style
                }
            };
            let style = if !app.search.is_empty()
                && !entry.parent
                && entry
                    .name
                    .to_lowercase()
                    .contains(&app.search.to_lowercase())
            {
                style.add_modifier(Modifier::UNDERLINED)
            } else {
                style
            };
            let item_area = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
            let fields = Layout::horizontal([
                Constraint::Min(1),
                Constraint::Length(if inner.width >= 40 { 26 } else { 10 }),
            ])
            .split(item_area);
            let name = format!(
                "{}{}{}",
                if selected { "*" } else { " " },
                entry.name,
                if entry.link {
                    "@"
                } else if entry.directory && !entry.parent {
                    "/"
                } else {
                    ""
                }
            );
            frame.render_widget(Paragraph::new(name).style(style), fields[0]);
            let size = if entry.directory {
                "<DIR>".into()
            } else {
                size(entry.size_bytes)
            };
            let details = if inner.width >= 40 {
                format!(
                    "{size:>9} {}",
                    chrono::DateTime::<chrono::Local>::from(entry.modified)
                        .format("%y-%m-%d %H:%M")
                )
            } else {
                format!("{size:>9} ")
            };
            frame.render_widget(Paragraph::new(details).style(style), fields[1]);
        }
    }
}

fn draw_find_entries(frame: &mut Frame, area: Rect, app: &mut App, cursor_style: Style) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(crate::file_colors::base().fg(Color::Cyan))
        .title(" Relative path · h/l scroll · Enter reveals ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.rows = inner.height.max(1) as usize;
    let start = app.cursor / app.rows * app.rows;
    let horizontal = app.recursive.as_ref().unwrap().horizontal;
    for (row, entry) in app
        .entries
        .iter()
        .skip(start)
        .take(inner.height as usize)
        .enumerate()
    {
        let index = start + row;
        let style = if index == app.cursor {
            cursor_style
        } else {
            let style = crate::file_colors::entry_style(entry);
            if app.selected.contains(&entry.path) {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            }
        };
        let path = entry.path.strip_prefix(&app.cwd).unwrap_or(&entry.path);
        let path = if path.as_os_str().is_empty() {
            std::path::Path::new(".")
        } else {
            path
        };
        let label = format!(
            "{}{}",
            path.display().to_string().escape_debug(),
            if entry.link {
                "@"
            } else if entry.directory {
                "/"
            } else {
                ""
            }
        );
        let line = Rect::new(inner.x, inner.y + row as u16, inner.width, 1);
        frame.render_widget(
            Paragraph::new(if app.selected.contains(&entry.path) {
                "* "
            } else {
                "  "
            })
            .style(style),
            line,
        );
        frame.render_widget(
            Paragraph::new(label).style(style).scroll((0, horizontal)),
            Rect::new(
                line.x + 2.min(line.width),
                line.y,
                line.width.saturating_sub(2),
                1,
            ),
        );
    }
}

fn draw_directory_picker(frame: &mut Frame, picker: &mut DirectoryPicker) {
    let area = frame.area();
    let popup = centered(
        area,
        area.width.saturating_sub(8).max(28),
        area.height.saturating_sub(2),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(format!(
            " Choose destination [{}] ",
            picker.browser.mode_label()
        ))
        .title_bottom(" F9 choose · Esc cancel ")
        .style(base());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let sections = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    let path = format!("Path {}", picker.browser.cwd.display());
    let scroll = Line::from(path.as_str())
        .width()
        .saturating_sub(sections[0].width as usize)
        .min(u16::MAX as usize) as u16;
    frame.render_widget(
        Paragraph::new(path)
            .style(base().fg(Color::Yellow))
            .scroll((0, scroll)),
        sections[0],
    );
    draw_entries(frame, sections[1], &mut picker.browser, active_cursor());
    let status = if matches!(picker.browser.modal, Some(Modal::Search { .. })) {
        format!(
            "/{} · {}",
            picker.browser.search,
            picker.browser.status_line()
        )
    } else {
        picker.browser.status_line()
    };
    if matches!(picker.browser.modal, Some(Modal::Search { .. })) {
        draw_text_input(
            frame,
            sections[2],
            &status,
            picker.browser.search.len() + 1,
            base().fg(Color::Yellow),
        );
    } else {
        frame.render_widget(
            Paragraph::new(status).style(base().fg(Color::Yellow)),
            sections[2],
        );
    }
    let buttons = Line::from(vec![
        Span::styled(
            "[Use directory]",
            if picker.focus == PickerFocus::UseDirectory {
                bar().add_modifier(Modifier::BOLD)
            } else {
                base()
            },
        ),
        Span::raw(" "),
        Span::styled(
            "[Cancel]",
            if picker.focus == PickerFocus::Cancel {
                bar().add_modifier(Modifier::BOLD)
            } else {
                base()
            },
        ),
    ]);
    frame.render_widget(Paragraph::new(buttons).style(base()), sections[3]);
    if let Some(Modal::Bookmark(dialog)) = &picker.browser.modal {
        draw_bookmarks(frame, area, dialog, &picker.browser.cwd);
    }
}

fn draw_bookmarks(
    frame: &mut Frame,
    area: Rect,
    dialog: &BookmarkDialog,
    directory: &std::path::Path,
) {
    let letters = dialog.letters();
    // All 26 slots, two hint rows, two feedback rows, and borders.
    let popup = centered(
        area,
        area.width.saturating_sub(4).min(100),
        32.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(format!(" {} ", dialog.title()))
        .title_bottom(" a-z choose · ↑↓ select · Del remove · Enter · Esc cancel ")
        .style(base());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let sections = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .split(inner);
    let hint = match dialog.purpose {
        BookmarkPurpose::Save => format!("Save folder: {}\nChoose a-z; an occupied slot will be replaced.", directory.display().to_string().escape_debug()),
        BookmarkPurpose::Jump => "Choose a saved folder with its letter or Enter.\nLocal and each SSH user/host have separate bookmarks.".into(),
    };
    frame.render_widget(
        Paragraph::new(hint).style(base().fg(Color::Yellow)),
        sections[0],
    );
    let start = dialog
        .cursor
        .saturating_sub(sections[1].height.saturating_sub(1) as usize);
    let lines: Vec<_> = letters
        .iter()
        .enumerate()
        .skip(start)
        .take(sections[1].height as usize)
        .map(|(index, letter)| {
            let directory = dialog
                .store
                .marks
                .get(letter)
                .map(|path| path.display().to_string().escape_debug().to_string())
                .unwrap_or_else(|| "[empty]".into());
            Line::styled(
                format!(" {letter}  {directory}"),
                if index == dialog.cursor {
                    bar()
                } else if !dialog.store.marks.contains_key(letter) {
                    base().fg(Color::DarkGray)
                } else {
                    base()
                },
            )
        })
        .collect();
    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new("No saved bookmarks. Esc, then m to save this folder.").style(base()),
            sections[1],
        );
    } else {
        frame.render_widget(Paragraph::new(lines), sections[1]);
    }
    frame.render_widget(
        Paragraph::new(dialog.error.as_str())
            .style(base().fg(Color::Yellow))
            .wrap(Wrap { trim: false }),
        sections[2],
    );
}

fn draw_compression(frame: &mut Frame, area: Rect, dialog: &Compression) {
    let popup = centered(
        area,
        area.width.saturating_sub(4).min(100),
        13.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(" Compress files/folders ")
        .style(base());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(
        Paragraph::new(format!(
            "Input: {} {}",
            dialog.targets.len(),
            if dialog.targets.len() == 1 {
                "file/folder"
            } else {
                "files/folders"
            }
        ))
        .style(base()),
        rows[0],
    );
    let mut formats = vec![Span::raw("Format: ")];
    formats.extend(FORMATS.iter().enumerate().map(|(index, extension)| {
        Span::styled(
            format!(" {extension} "),
            if index == dialog.format {
                if dialog.focus == CompressionFocus::Format {
                    bar().add_modifier(Modifier::BOLD)
                } else {
                    base()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                }
            } else {
                base()
            },
        )
    }));
    frame.render_widget(Paragraph::new(Line::from(formats)).style(base()), rows[1]);
    frame.render_widget(
        Paragraph::new("Archive name (without extension):").style(base()),
        rows[2],
    );
    if dialog.focus == CompressionFocus::Name {
        draw_text_input(frame, rows[3], &dialog.name, dialog.name.len(), bar());
    } else {
        let scroll = Line::from(dialog.name.as_str())
            .width()
            .saturating_sub(rows[3].width.saturating_sub(1) as usize)
            .min(u16::MAX as usize) as u16;
        frame.render_widget(
            Paragraph::new(dialog.name.as_str())
                .scroll((0, scroll))
                .style(base()),
            rows[3],
        );
    }
    frame.render_widget(
        Paragraph::new(format!(
            "Output folder: {}",
            dialog.directory.join("").display()
        ))
        .style(base()),
        rows[4],
    );
    frame.render_widget(
        Paragraph::new(format!(
            "Output file: {}{}",
            dialog.name, FORMATS[dialog.format]
        ))
        .wrap(ratatui::widgets::Wrap { trim: false })
        .style(base().fg(Color::Yellow)),
        rows[5],
    );
    frame.render_widget(
        Paragraph::new(dialog.error.as_str())
            .wrap(ratatui::widgets::Wrap { trim: false })
            .style(base().fg(Color::Yellow)),
        rows[6],
    );
    let buttons = Line::from(vec![
        Span::styled(
            " [ OK ] ",
            if dialog.focus == CompressionFocus::Ok {
                bar().add_modifier(Modifier::BOLD)
            } else {
                base()
            },
        ),
        Span::styled(
            " [ Cancel ] ",
            if dialog.focus == CompressionFocus::Cancel {
                bar().add_modifier(Modifier::BOLD)
            } else {
                base()
            },
        ),
    ]);
    frame.render_widget(Paragraph::new(buttons).style(base()), rows[7]);
    frame.render_widget(
        Paragraph::new("↑↓/Tab: field  ←→: format/button  Ctrl+U: clear  Enter: OK  Esc: cancel")
            .style(base().fg(Color::Yellow)),
        rows[8],
    );
}

fn draw_side(frame: &mut Frame, area: Rect, browser: &mut App, label: &str, cursor_style: Style) {
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(area);
    frame.render_widget(
        Paragraph::new(format!("{label}: {}", browser.cwd.display()))
            .style(base().fg(Color::Yellow)),
        rows[0],
    );
    draw_entries(frame, rows[1], browser, cursor_style);
    frame.render_widget(
        Paragraph::new(format!(
            "{} marked · {}",
            browser.selected.len(),
            browser.status_line()
        ))
        .style(base().fg(Color::Yellow)),
        rows[2],
    );
}

fn draw_transfer(frame: &mut Frame, area: Rect, transfer: &Transfer, host: &str) {
    let popup = centered(
        area,
        area.width.saturating_sub(4).min(96),
        13.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(" Copy confirmation ")
        .style(remote_base())
        .border_style(remote_accent());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let direction = if transfer.direction == Direction::Upload {
        "Local → Remote"
    } else {
        "Remote → Local"
    };
    let (source, destination) = if transfer.direction == Direction::Upload {
        (
            "Local",
            format!("{host}:{}", transfer.destination.display()),
        )
    } else {
        (host, format!("Local:{}", transfer.destination.display()))
    };
    let names = transfer
        .paths
        .iter()
        .take(2)
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(2),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    for (row, text) in [
        format!("Copy {} entries? {direction}", transfer.paths.len()),
        format!("Source: {source}"),
        names,
        format!("Destination: {destination}"),
        "Existing regular files require overwrite confirmation.".into(),
    ]
    .into_iter()
    .enumerate()
    {
        frame.render_widget(
            Paragraph::new(text)
                .wrap(ratatui::widgets::Wrap { trim: false })
                .style(if row == 0 || row == 3 {
                    remote_accent()
                } else {
                    remote_base()
                }),
            rows[row],
        );
    }
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                " [ Yes ] ",
                if transfer.confirm {
                    remote_focus()
                } else {
                    remote_base()
                },
            ),
            Span::styled(
                " [ No ] ",
                if transfer.confirm {
                    remote_base()
                } else {
                    remote_focus()
                },
            ),
            Span::styled(
                "  Y/N or h/l/←→/Tab · Enter accepts · Esc cancels",
                remote_accent(),
            ),
        ])),
        rows[5],
    );
}

fn draw_overwrite(frame: &mut Frame, area: Rect, prompt: &Overwrite) {
    let popup = centered(
        area,
        area.width.saturating_sub(4).min(90),
        9.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(" Copy conflict ")
        .style(remote_base())
        .border_style(remote_accent());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let filename = prompt
        .target
        .file_name()
        .unwrap_or(prompt.target.as_os_str());
    let rows = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(2),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(inner);
    frame.render_widget(
        Paragraph::new(format!("Over write file {}?", filename.to_string_lossy()))
            .style(remote_accent())
            .wrap(ratatui::widgets::Wrap { trim: false }),
        rows[0],
    );
    if let Some(directory) = prompt.target.parent() {
        frame.render_widget(
            Paragraph::new(format!("Destination directory {}", directory.display()))
                .style(remote_base())
                .wrap(ratatui::widgets::Wrap { trim: false }),
            rows[1],
        );
    }
    let buttons: Vec<_> = OverwriteChoice::OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (_, label))| {
            Span::styled(
                format!(" [ {label} ] "),
                if index == prompt.cursor {
                    remote_focus()
                } else {
                    remote_base()
                },
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(Line::from(buttons)), rows[2]);
    frame.render_widget(
        Paragraph::new("Y/N/A/0 or arrows/Tab · Enter applies · Esc cancels copy")
            .style(remote_accent()),
        rows[3],
    );
}

fn draw_sync(frame: &mut Frame, area: Rect, dialog: &SyncDialog, host: &str) {
    let popup = centered(
        area,
        area.width.saturating_sub(4).min(100),
        15.min(area.height.saturating_sub(2)),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title(" Rsync directory contents ")
        .style(remote_base())
        .border_style(remote_accent());
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let direction = if dialog.direction == Direction::Upload {
        "Local → Remote"
    } else {
        "Remote → Local"
    };
    let lines = [
        format!("Local:  {}", dialog.local.display()),
        format!("Remote: {host}:{}", dialog.remote.display()),
        format!("Direction: {direction}"),
        format!(
            "[{}] -a  Archive: recurse; preserve links, times, permissions, owner/group",
            if dialog.archive { "x" } else { " " }
        ),
        format!(
            "[{}] -u  Skip destination files with newer timestamps",
            if dialog.update { "x" } else { " " }
        ),
        format!(
            "[{}] -z  Compress data during transfer",
            if dialog.compress { "x" } else { " " }
        ),
        format!(
            "[{}] --delete-delay  Permanently delete destination-only entries",
            if dialog.delete { "x" } else { " " }
        ),
        "[ Preview: dry run ]".into(),
        "[ Sync ]".into(),
        "[ Cancel ]".into(),
        "Updates existing files. Includes hidden files and all directory contents.".into(),
        "↑↓/Tab: field  Space/←→: toggle  Enter: select  Esc: cancel".into(),
    ];
    for (index, line) in lines.iter().enumerate() {
        let y = inner.y + index as u16;
        if y >= inner.bottom() {
            break;
        }
        let selected = index >= 2 && index == dialog.cursor + 2;
        let style = if selected {
            remote_focus()
        } else if index < 3 || (7..=9).contains(&index) || index == 11 {
            remote_accent()
        } else if index == 6 && dialog.delete {
            remote_base()
                .fg(Color::LightRed)
                .add_modifier(Modifier::BOLD)
        } else {
            remote_base()
        };
        let content = if !selected && (3..=6).contains(&index) {
            Line::from(vec![
                Span::styled(
                    &line[..3],
                    if index == 6 && dialog.delete {
                        style
                    } else {
                        remote_accent()
                    },
                ),
                Span::styled(&line[3..], style),
            ])
        } else {
            Line::styled(line.as_str(), style)
        };
        frame.render_widget(
            Paragraph::new(content).style(style),
            Rect::new(inner.x, y, inner.width, 1),
        );
    }
}

fn draw_connection_prompt(frame: &mut Frame, prompt: &crate::connections::Prompt) {
    let area = frame.area();
    let popup = centered(
        area,
        area.width.saturating_sub(8).min(100),
        area.height.saturating_sub(2).min(16),
    );
    frame.render_widget(Clear, popup);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .title("SFTP: SSH alias [remote directory]")
        .style(base().bg(Color::Rgb(0, 70, 110)));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let rows = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);
    draw_text_input(frame, rows[0], &prompt.text, prompt.cursor, base());
    frame.render_widget(Paragraph::new("Enter: connect  Esc: cancel  Ctrl+U: clear\nUp/Down: history or active matches  Tab/Shift+Tab: complete  Left/Right: edit").style(base().fg(Color::Yellow)), rows[1]);
    frame.render_widget(
        Paragraph::new(prompt.error.as_str())
            .style(base().fg(Color::Yellow))
            .wrap(Wrap { trim: false }),
        rows[2],
    );
    frame.render_widget(
        Paragraph::new("Recent connections (newest first):").style(base().fg(CYAN)),
        rows[3],
    );
    let suggestions = prompt.suggestions();
    let selected = suggestions
        .iter()
        .position(|text| *text == prompt.text)
        .unwrap_or(0);
    let start = selected.saturating_sub((rows[4].height as usize).saturating_sub(1));
    let entries: Vec<_> = suggestions
        .iter()
        .skip(start)
        .take(rows[4].height as usize)
        .map(|text| {
            Line::from(Span::styled(
                *text,
                if *text == prompt.text { bar() } else { base() },
            ))
        })
        .collect();
    let entries = if entries.is_empty() {
        vec![Line::from(
            "No recent matches; type an SSH alias, e.g. storage /data",
        )]
    } else {
        entries
    };
    frame.render_widget(Paragraph::new(entries).style(base()), rows[4]);
    frame.render_widget(
        Paragraph::new("Uses OpenSSH config, keys and agent; quote paths containing spaces.")
            .style(base().fg(Color::Yellow)),
        rows[5],
    );
}
