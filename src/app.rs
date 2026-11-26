use crate::logging::{self, Group};
use crate::{
    bookmarks::{Dialog as BookmarkDialog, Purpose as BookmarkPurpose, Scope as BookmarkScope},
    compress::{Compression, FORMATS, Focus as CompressionFocus, WorkArchive},
    config::Config,
    connections::{self, Prompt as ConnectionPrompt},
    files::{self, Entry, Sort},
    listing::{Reader, Request},
    menu::{self, Binding as MenuBinding, Command as MenuCommand},
    preview::{self, Prepared},
    remote::{
        Direction, Job as RemoteJob, Outcome, Overwrite, OverwriteChoice, Progress, Remote,
        SyncDialog, SyncRun, Task, Transfer,
    },
    shell_find,
    tree::{Command as TreeCommand, Tree},
    ui,
};
use anyhow::{Context, Result, bail};
use crossterm::{
    event::{self, Event, KeyCode as K, KeyEvent, KeyEventKind, KeyModifiers as M},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::{
    collections::HashSet,
    fs,
    io::{self, IsTerminal, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Screen = Terminal<CrosstermBackend<io::Stdout>>;

fn pager_command(path: &Path) -> Result<Command> {
    let pager = match std::env::var("PAGER") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => "less".into(),
        Err(err) => return Err(err).context("PAGER must contain valid UTF-8"),
    };
    let words = shlex::split(&pager).context("Invalid PAGER: unmatched quote or escape")?;
    let (program, args) = words
        .split_first()
        .filter(|(program, _)| !program.is_empty())
        .context("PAGER must name a program, for example less or less -R")?;
    let mut command = Command::new(program);
    command.args(args).arg(path);
    Ok(command)
}

fn ensure_rename_name(text: &str) -> Result<()> {
    anyhow::ensure!(
        !text.is_empty() && text != "." && text != ".." && !text.contains('/'),
        "Rename a find hit with a filename only; use Move for another directory"
    );
    Ok(())
}

#[path = "remote_actions.rs"]
mod remote_actions;

#[path = "find_view.rs"]
mod find_view;

#[derive(Clone, Copy)]
pub enum Action {
    Copy,
    Move,
    Rename,
    Mkdir,
    Goto,
    Shell,
    Command,
    Select,
    Deselect,
}

#[derive(Clone, Copy)]
pub enum DeleteAction {
    Trash,
    Permanent,
}

pub struct InputDialog {
    pub action: Action,
    pub title: String,
    pub text: String,
    pub error: String,
    pub hint: String,
    pub bookmarks: Vec<(char, PathBuf)>,
    pub bookmark_cursor: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum PickerFocus {
    Files,
    UseDirectory,
    Cancel,
}

pub struct DirectoryPicker {
    pub browser: Box<App>,
    pub input: InputDialog,
    pub focus: PickerFocus,
}

enum PickerCommand {
    Stay,
    Choose,
    Cancel,
}

impl InputDialog {
    fn set_directory(&mut self, path: &Path) -> Result<()> {
        let text = path
            .to_str()
            .context("The chosen path cannot be represented as UTF-8 text")?;
        self.text = if text.ends_with('/') {
            text.into()
        } else {
            format!("{text}/")
        };
        self.error.clear();
        self.bookmark_cursor = None;
        Ok(())
    }
}

pub enum TreePurpose {
    Navigate,
    Destination(InputDialog),
}

struct VisualSelection {
    anchor: usize,
    before: HashSet<PathBuf>,
}

enum SearchDirection {
    Forward,
    Backward,
}

enum ReturnToBrowser<'a> {
    AfterEnter,
    Immediately { intro: Option<&'static str> },
    Finder(&'a mut shell_find::Capture),
}

enum MoveAuthorization {
    AtomicOnly,
    CopyAndRemoveAllowed,
}

pub enum Modal {
    FindNoHits,
    Bookmark(BookmarkDialog),
    Connect(ConnectionPrompt),
    CloseRemote {
        confirm: bool,
    },
    Transfer(Transfer),
    Overwrite(Overwrite),
    Sync(SyncDialog),
    Compress(Compression),
    Extract {
        targets: Vec<PathBuf>,
        confirm: bool,
    },
    CrossFilesystemMove {
        plan: Vec<(PathBuf, PathBuf)>,
        input: InputDialog,
        confirm: bool,
    },
    DirectoryPicker(DirectoryPicker),
    Search {
        original_search: String,
        original_cursor: usize,
        matched: bool,
    },
    Delete {
        action: DeleteAction,
        targets: Vec<PathBuf>,
        confirm: bool,
    },
    Tree {
        tree: Tree,
        purpose: TreePurpose,
    },
    Input(InputDialog),
    View {
        title: String,
        text: String,
        offset: u16,
    },
    Menu {
        cursor: usize,
    },
}

enum LoadKind {
    Refresh,
    Navigate,
    Back,
    Forward,
    Search,
    Reveal(Entry),
    ShellFind(shell_find::Results),
}

struct DirectorySnapshot {
    entries: Vec<Entry>,
    selected: HashSet<PathBuf>,
    cursor: usize,
    columns: usize,
    search: String,
    search_results: bool,
    limited: bool,
    sort: Sort,
    reverse: bool,
}

enum FindQuery {
    Glob(crate::find::Pattern),
    Shell(String),
}

pub struct FindView {
    query: FindQuery,
    pub scan: Option<crate::find::Scan>,
    pub summary: crate::find::Summary,
    pub stopped: bool,
    pub horizontal: u16,
    no_hits_pending: bool,
    resume_cursor: Option<PathBuf>,
    original: DirectorySnapshot,
}

impl FindView {
    pub fn label(&self) -> &str {
        match &self.query {
            FindQuery::Glob(pattern) => &pattern.text,
            FindQuery::Shell(command) => command,
        }
    }
}

struct SearchSnapshot {
    entries: Vec<Entry>,
    limited: bool,
    results: bool,
}

struct Loading {
    path: PathBuf,
    started: Instant,
    kind: LoadKind,
    cursor_path: Option<PathBuf>,
}

pub struct App {
    pub remote: Option<Arc<crate::remote::Remote>>,
    pub peer: Option<Box<App>>,
    pub job: Option<RemoteJob>,
    ready_preview: Option<Prepared>,
    previous_columns: usize,
    pub cwd: PathBuf,
    pub entries: Vec<Entry>,
    pub cursor: usize,
    pub selected: HashSet<PathBuf>,
    pub columns: usize,
    pub rows: usize,
    pub hidden: bool,
    pub sort: Sort,
    pub reverse: bool,
    pub search: String,
    pub status: String,
    pub modal: Option<Modal>,
    pub quit: bool,
    config: Arc<Config>,
    pub limited: bool,
    pub search_results: bool,
    pub recursive: Option<FindView>,
    reader: Reader,
    loading: Option<Loading>,
    search_snapshot: Option<SearchSnapshot>,
    visual: Option<VisualSelection>,
    pending_g: bool,
    back: Vec<PathBuf>,
    forward: Vec<PathBuf>,
    pending: Vec<PathBuf>,
}

impl App {
    fn operation_group(&self, local: Group) -> Group {
        if self.remote.is_some() {
            Group::Ssh
        } else {
            local
        }
    }

    fn new(cwd: PathBuf, config: Arc<Config>) -> Self {
        Self {
            remote: None,
            peer: None,
            job: None,
            ready_preview: None,
            previous_columns: 2,
            cwd,
            entries: Vec::new(),
            cursor: 0,
            selected: HashSet::new(),
            columns: 2,
            rows: 1,
            hidden: false,
            sort: Sort::Name,
            reverse: false,
            search: String::new(),
            status: "hjkl move · / search · : commands · ! shell · q exit".into(),
            modal: None,
            quit: false,
            config,
            limited: false,
            search_results: false,
            recursive: None,
            reader: Reader::new(),
            loading: None,
            search_snapshot: None,
            visual: None,
            pending_g: false,
            back: Vec::new(),
            forward: Vec::new(),
            pending: Vec::new(),
        }
    }

    fn load(&mut self, path: PathBuf, kind: LoadKind, query: String) -> Result<()> {
        self.restore_find();
        self.visual = None;
        self.reader.start(Request {
            remote: self.remote.clone(),
            path: path.clone(),
            hidden: self.hidden,
            sort: self.sort,
            reverse: self.reverse,
            query,
        });
        self.loading = Some(Loading {
            path,
            kind,
            started: Instant::now(),
            cursor_path: self.entries.get(self.cursor).map(|e| e.path.clone()),
        });
        self.poll_listing()
    }

    fn refresh(&mut self) -> Result<()> {
        if let Some(view) = &self.recursive {
            return match &view.query {
                FindQuery::Glob(pattern) => self.restart_find(pattern.clone()),
                FindQuery::Shell(_) => self.refresh_shell_find(),
            };
        }
        let query = if self.search_results {
            self.search.clone()
        } else {
            String::new()
        };
        self.load(self.cwd.clone(), LoadKind::Refresh, query)?;
        Ok(())
    }

    fn navigate(&mut self, path: PathBuf) -> Result<()> {
        self.restore_find();
        self.load(path, LoadKind::Navigate, String::new())?;
        Ok(())
    }

    pub fn busy(&self) -> bool {
        self.loading.is_some()
    }

    pub fn status_line(&self) -> String {
        if self.job.is_none()
            && let Some(view) = &self.recursive
        {
            return self.find_status(view);
        }
        if let Some(job) = &self.job {
            return format!(
                "{} · {} bytes · {} · Esc cancels",
                job.description,
                job.bytes.load(std::sync::atomic::Ordering::Relaxed),
                self.status,
            );
        }
        if let Some(load) = &self.loading {
            let elapsed = load.started.elapsed();
            let spinner = ['-', '\\', '|', '/'][(elapsed.as_millis() / 100 % 4) as usize];
            return if elapsed >= Duration::from_secs(1) {
                format!(
                    "{spinner} reading dir {} · Esc cancels",
                    load.path.display()
                )
            } else {
                format!("{spinner} reading directory · Esc cancels")
            };
        }
        if self.limited {
            return format!(
                "LIMIT 5000 · / searches whole directory; refine query · {}",
                self.status
            );
        }
        if self.search_results {
            return format!("Search results · Esc restores listing · {}", self.status);
        }
        self.status.clone()
    }

    pub fn poll_listing(&mut self) -> Result<()> {
        self.poll_find()?;
        if let Some(peer) = &mut self.peer {
            peer.poll_listing()?;
        }
        let mut completion = None;
        if let Some(job) = &mut self.job {
            while let Ok(progress) = job.events.try_recv() {
                match progress {
                    Progress::Item(path) => self.status = path.display().to_string(),
                    Progress::Overwrite(prompt) => {
                        if !job.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                            self.modal = Some(Modal::Overwrite(prompt));
                        }
                    }
                    Progress::Done(result) => {
                        completion = Some((
                            result,
                            job.cancel.load(std::sync::atomic::Ordering::Relaxed),
                        ));
                        break;
                    }
                }
            }
        }
        if let Some((result, cancelled)) = completion {
            self.job = None;
            if matches!(self.modal, Some(Modal::Overwrite(_))) {
                self.modal = None;
            }
            match result {
                Ok(Outcome::Information(_)) if cancelled => {
                    self.status = "File information cancelled".into();
                }
                Ok(Outcome::Information(details)) => {
                    self.view("File information".into(), details);
                }
                Ok(Outcome::Preview(prepared)) if cancelled => {
                    prepared.remove()?;
                    self.status = "Remote preview cancelled".into();
                }
                Ok(Outcome::Preview(prepared)) => {
                    self.ready_preview = Some(prepared);
                    self.status = "Remote preview ready".into();
                }
                Ok(Outcome::Changed) => {
                    self.refresh()?;
                    if let Some(peer) = &mut self.peer {
                        peer.refresh()?;
                    }
                    self.status = "Remote operation complete".into();
                }
                Err(error) => {
                    if cancelled {
                        logging::trace(
                            Group::Ssh,
                            "Remote operation cancelled; partial work may remain",
                            &self.cwd,
                        )?;
                        self.refresh()?;
                        if let Some(peer) = &mut self.peer {
                            peer.refresh()?;
                        }
                        self.status = format!(
                            "Remote operation cancelled; partial work may remain. {}",
                            logging::error_notice()
                        );
                    } else if error.downcast_ref::<preview::TooLarge>().is_some() {
                        self.preview_warning(&error)?;
                    } else {
                        logging::error(
                            Group::Ssh,
                            &format!("[VIMDIR-10] Remote operation failed: {error:#}"),
                            &self.cwd,
                        )?;
                        self.refresh()?;
                        if let Some(peer) = &mut self.peer {
                            peer.refresh()?;
                        }
                        let causes = error
                            .chain()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        self.view("Remote operation failed".into(), format!("[VIMDIR-10]\n\n{causes}\n\nPartial work may remain; sources are preserved on copy failures.\n\n{}\n\nEsc to return", logging::error_notice()));
                    }
                }
            }
        }
        if !self.busy() && !matches!(self.modal, Some(Modal::Search { .. })) {
            self.search_snapshot = None;
        }
        if let Some(Modal::DirectoryPicker(picker)) = &mut self.modal {
            picker.browser.poll_listing()?;
        }
        let Some(result) = self.reader.poll() else {
            return Ok(());
        };
        let Some(load) = self.loading.take() else {
            return Ok(());
        };
        let mut listing = match result {
            Ok(listing) => listing,
            Err(err) => {
                self.status = format!("[VIMDIR-6] Read {} failed: {err:#}", load.path.display());
                logging::error(
                    self.operation_group(Group::Navigation),
                    &self.status,
                    &load.path,
                )?;
                if let LoadKind::ShellFind(results) = load.kind {
                    let status = std::mem::take(&mut self.status);
                    self.show_shell_find(results);
                    self.status = status;
                }
                return Ok(());
            }
        };
        if let LoadKind::Reveal(target) = &load.kind
            && listing.limited
            && !listing
                .entries
                .iter()
                .any(|entry| entry.path == target.path)
        {
            // Keep a recursive hit visible even beyond the ordinary directory cap.
            listing.entries.pop();
            listing.entries.push(target.clone());
        }
        match load.kind {
            LoadKind::Navigate
            | LoadKind::Back
            | LoadKind::Forward
            | LoadKind::Reveal(_)
            | LoadKind::ShellFind(_) => {
                let old = std::mem::replace(&mut self.cwd, listing.path.clone());
                match &load.kind {
                    LoadKind::Navigate | LoadKind::Reveal(_) | LoadKind::ShellFind(_) => {
                        self.back.push(old.clone());
                        self.forward.clear();
                    }
                    LoadKind::Back => {
                        self.back.pop();
                        self.forward.push(old.clone());
                    }
                    LoadKind::Forward => {
                        self.forward.pop();
                        self.back.push(old.clone());
                    }
                    _ => unreachable!(),
                }
                self.selected.clear();
                self.search.clear();
                self.search_results = false;
                self.cursor = listing
                    .entries
                    .iter()
                    .position(|e| match &load.kind {
                        LoadKind::Reveal(target) => e.path == target.path,
                        _ => e.path == old,
                    })
                    .unwrap_or(0);
                self.status = format!("Directory: {}", self.cwd.display());
            }
            LoadKind::Search => {
                self.cursor = listing.entries.iter().position(|e| !e.parent).unwrap_or(0);
                self.status = if listing.entries.iter().any(|e| !e.parent) {
                    "Search match".into()
                } else {
                    format!("No match: {}", self.search)
                };
            }
            LoadKind::Refresh => {
                self.cursor = load
                    .cursor_path
                    .and_then(|p| listing.entries.iter().position(|e| e.path == p))
                    .unwrap_or(self.cursor)
                    .min(listing.entries.len().saturating_sub(1));
                if !listing.limited && !self.search_results {
                    let paths: HashSet<_> = listing.entries.iter().map(|e| &e.path).collect();
                    self.selected.retain(|p| paths.contains(p));
                }
            }
        }
        self.cwd = listing.path;
        self.entries = listing.entries;
        self.limited = listing.limited;
        if let LoadKind::ShellFind(results) = load.kind {
            self.show_shell_find(results);
        }
        Ok(())
    }

    fn targets(&self) -> Vec<PathBuf> {
        if !self.selected.is_empty() {
            let mut paths: Vec<_> = self.selected.iter().cloned().collect();
            paths.sort();
            return paths;
        }
        self.entries
            .iter()
            .filter(|e| {
                !e.parent
                    && (self.selected.contains(&e.path)
                        || (self.selected.is_empty()
                            && self
                                .entries
                                .get(self.cursor)
                                .is_some_and(|current| current.path == e.path)))
            })
            .map(|e| e.path.clone())
            .collect()
    }

    pub fn input(&mut self, action: Action) {
        self.visual = None;
        self.pending = self.targets();
        let (title, text) = match action {
            Action::Copy => (
                "Copy to directory (or new filename for one entry)",
                self.cwd.display().to_string() + "/",
            ),
            Action::Move => (
                "Move to directory (or new filename for one entry)",
                self.cwd.display().to_string() + "/",
            ),
            Action::Rename => {
                self.pending = self
                    .entries
                    .get(self.cursor)
                    .filter(|e| !e.parent)
                    .map(|e| vec![e.path.clone()])
                    .unwrap_or_default();
                (
                    "Rename to",
                    self.pending
                        .first()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            }
            Action::Mkdir => ("Create directory", String::new()),
            Action::Goto => ("Change directory", self.cwd.display().to_string() + "/"),
            Action::Shell => ("! Shell command in current directory", String::new()),
            Action::Command => (
                ": vimdir command (cd, mkdir, fd, ssh, rsync, q)",
                String::new(),
            ),
            Action::Select => ("Select wildcard (* and ?)", "*".into()),
            Action::Deselect => ("Deselect wildcard (* and ?)", "*".into()),
        };
        let hint = match action {
            Action::Shell => format!(
                "$@ files · $1 first file · no quotes needed · {} {}\n\
                 Tip: Try fd '\\.rs$' or find . -name '*.rs'\n\
                 Results open in Vimdir. Ctrl+C keeps partial hits.",
                self.pending.len(),
                if self.pending.len() == 1 {
                    "path"
                } else {
                    "paths"
                }
            ),
            Action::Move if self.remote.is_some() => {
                "F9: browser · Move within this server; existing destinations are refused".into()
            }
            Action::Copy | Action::Move => "F9: browser  F10: tree".into(),
            _ => String::new(),
        };
        let mut error = String::new();
        let bookmarks = if matches!(action, Action::Copy | Action::Move) {
            let scope = self
                .remote
                .as_ref()
                .map(|remote| remote.bookmark_scope.clone())
                .unwrap_or(BookmarkScope::Local);
            match crate::bookmarks::Store::load(scope) {
                Ok(store) => store.marks.into_iter().collect(),
                Err(cause) => {
                    error = format!("[VIMDIR-13] Load directory bookmarks: {cause:#}");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        self.modal = Some(Modal::Input(InputDialog {
            action,
            title: title.into(),
            text,
            error,
            hint,
            bookmarks,
            bookmark_cursor: None,
        }));
    }

    fn path(&self, text: &str) -> Result<PathBuf> {
        let home = || {
            if let Some(remote) = &self.remote {
                return Ok(remote.home.clone());
            }
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .context("HOME is not set")
        };
        if text == "~" {
            return home();
        }
        if let Some(rest) = text.strip_prefix("~/") {
            return Ok(home()?.join(rest));
        }
        Ok(self.cwd.join(text))
    }

    fn submit(&mut self, input: InputDialog, terminal: &mut Screen) -> Result<()> {
        let action = input.action;
        let text = input.text.clone();
        if text.is_empty() {
            bail!("Input cannot be empty");
        }
        match action {
            Action::Goto => {
                let path = self.path(&text)?;
                return self.navigate(path);
            }
            // Shell handoff already refreshes or navigates. Refreshing again
            // here would cancel a destination listing that is still loading.
            Action::Shell => return self.shell_command(terminal, &text),
            Action::Command => {
                if text.split_whitespace().next() != Some("fd") {
                    return self.command(&text, terminal);
                }
                if let Err(error) = self.command(&text, terminal) {
                    let mut input = input;
                    input.error = format!("{error:#}");
                    self.modal = Some(Modal::Input(input));
                }
                return Ok(());
            }
            Action::Mkdir => {
                let path = self.path(&text)?;
                if self.remote.is_some() {
                    return self.start_remote_job("Creating directory", Task::Mkdir(path));
                }
                logging::trace(Group::Files, "WRITE mkdir", &path)?;
                fs::create_dir(&path)?;
            }
            Action::Select | Action::Deselect => {
                for entry in &self.entries {
                    if !entry.parent && wildcard(&text, &entry.name) {
                        if matches!(action, Action::Select) {
                            self.selected.insert(entry.path.clone());
                        } else {
                            self.selected.remove(&entry.path);
                        }
                    }
                }
                return Ok(());
            }
            Action::Copy | Action::Move | Action::Rename => {
                if self.pending.is_empty() {
                    bail!("No entries selected");
                }
                if self.recursive.is_some() {
                    crate::find::validate_sources(&self.pending, &self.entries)?;
                    if !matches!(action, Action::Rename) {
                        crate::find::validate_names(&self.pending)?;
                    }
                }
                if matches!(action, Action::Copy)
                    && let Some(peer) = self.peer.as_ref()
                {
                    let destination = peer.path(&text)?;
                    self.modal = Some(Modal::Transfer(Transfer {
                        paths: self.pending.clone(),
                        destination,
                        direction: if self.remote.is_some() {
                            Direction::Download
                        } else {
                            Direction::Upload
                        },
                        confirm: false,
                    }));
                    return Ok(());
                }
                let destination = if self.recursive.is_some() && matches!(action, Action::Rename) {
                    ensure_rename_name(&text)?;
                    self.pending[0]
                        .parent()
                        .context("Missing rename parent")?
                        .join(&text)
                } else {
                    self.path(&text)?
                };
                if self.remote.is_some() {
                    if matches!(action, Action::Copy) {
                        bail!("Use c to copy to the other pane");
                    }
                    let task = if matches!(action, Action::Rename) {
                        Task::Rename(vec![(self.pending[0].clone(), destination)])
                    } else {
                        Task::Move {
                            paths: self.pending.clone(),
                            destination,
                        }
                    };
                    return self.start_remote_job("Moving remote entries", task);
                }
                let into_dir = !matches!(action, Action::Rename) && destination.is_dir();
                if self.pending.len() > 1 && !into_dir {
                    bail!("Multiple entries require an existing destination directory");
                }
                let plan: Vec<_> = self
                    .pending
                    .iter()
                    .map(|src| {
                        let target = if into_dir {
                            destination.join(src.file_name().unwrap())
                        } else {
                            destination.clone()
                        };
                        (src.clone(), target)
                    })
                    .collect();
                for (src, dst) in &plan {
                    files::validate_target(src, dst)?;
                }
                if matches!(action, Action::Move) {
                    let mut crosses_filesystems = false;
                    for (src, dst) in &plan {
                        crosses_filesystems |= files::crosses_filesystems(src, dst)?;
                    }
                    if crosses_filesystems {
                        self.modal = Some(Modal::CrossFilesystemMove {
                            plan,
                            input,
                            confirm: false,
                        });
                        return Ok(());
                    }
                    return self.move_plan(plan, input, MoveAuthorization::AtomicOnly);
                }
                for (src, dst) in plan {
                    let result = if matches!(action, Action::Copy) {
                        files::copy(&src, &dst)
                    } else {
                        files::rename_entry(&src, &dst, Group::Files)
                    };
                    result.with_context(|| {
                        format!(
                            "{} → {} (partial work may remain)",
                            src.display(),
                            dst.display()
                        )
                    })?;
                }
            }
        }
        if self.recursive.is_none() {
            self.selected.clear();
        }
        self.refresh()?;
        self.status = "Done".into();
        Ok(())
    }

    fn move_plan(
        &mut self,
        plan: Vec<(PathBuf, PathBuf)>,
        input: InputDialog,
        authorization: MoveAuthorization,
    ) -> Result<()> {
        // Revalidate the whole remaining batch after a confirmation, before changing anything.
        for (source, target) in &plan {
            files::validate_target(source, target)?;
        }
        for (index, (source, target)) in plan.iter().enumerate() {
            let outcome = files::move_entry(source, target, Group::Files).with_context(|| {
                format!(
                    "Move {} → {} (earlier entries may already have moved)",
                    source.display(),
                    target.display()
                )
            })?;
            match outcome {
                files::MoveOutcome::Moved => {}
                files::MoveOutcome::CrossFilesystem => match authorization {
                    MoveAuthorization::AtomicOnly => {
                        // Device IDs cannot identify every kernel rename boundary.
                        // EXDEV still requires consent before any copy is attempted.
                        let remaining = plan[index..].to_vec();
                        self.pending = remaining.iter().map(|(source, _)| source.clone()).collect();
                        self.refresh()?;
                        self.modal = Some(Modal::CrossFilesystemMove {
                            plan: remaining,
                            input,
                            confirm: false,
                        });
                        return Ok(());
                    }
                    MoveAuthorization::CopyAndRemoveAllowed => {
                        files::copy_then_remove(source, target).with_context(|| {
                            format!(
                                "Move {} → {} (partial work may remain)",
                                source.display(),
                                target.display()
                            )
                        })?
                    }
                },
            }
        }
        if self.recursive.is_none() {
            self.selected.clear();
        }
        self.refresh()?;
        self.status = "Done".into();
        Ok(())
    }

    fn confirm_delete(&mut self, action: DeleteAction) -> Result<()> {
        if self.remote.is_some() && matches!(action, DeleteAction::Trash) {
            bail!("Remote trash is unavailable; use D for confirmed permanent deletion");
        }
        self.visual = None;
        let targets = self.targets();
        if targets.is_empty() {
            bail!("No entries selected");
        }
        if self.recursive.is_some() {
            crate::find::validate_sources(&targets, &self.entries)?;
        }
        self.modal = Some(Modal::Delete {
            action,
            targets,
            confirm: false,
        });
        Ok(())
    }

    fn delete(&mut self, targets: Vec<PathBuf>, action: DeleteAction) -> Result<()> {
        if self.remote.is_some() {
            if matches!(action, DeleteAction::Trash) {
                bail!("Remote trash is unavailable; use D for confirmed permanent deletion");
            }
            return self.start_remote_job("Deleting remote entries", Task::Delete(targets));
        }
        for path in &targets {
            let result = match action {
                DeleteAction::Trash => files::trash(path),
                DeleteAction::Permanent => files::remove(path),
            };
            result.with_context(|| {
                format!(
                    "Remove {} (earlier entries may already have been processed)",
                    path.display()
                )
            })?;
        }
        if self.recursive.is_none() {
            self.selected.clear();
        }
        self.refresh()?;
        self.status = format!(
            "{} {} {}",
            match action {
                DeleteAction::Trash => "Trashed",
                DeleteAction::Permanent => "Deleted",
            },
            targets.len(),
            if targets.len() == 1 {
                "entry"
            } else {
                "entries"
            }
        );
        Ok(())
    }

    fn view(&mut self, title: String, text: String) {
        self.modal = Some(Modal::View {
            title,
            text,
            offset: 0,
        });
    }

    fn viewer(&mut self, terminal: &mut Screen) -> Result<()> {
        let Some(entry) = self.entries.get(self.cursor) else {
            return Ok(());
        };
        let path = entry.path.clone();
        if self.remote.is_some() {
            if entry.directory || entry.parent {
                bail!("Select a regular remote file to preview");
            }
            if let Err(error) = preview::check_size(entry.size_bytes) {
                return self.preview_warning(&error);
            }
            return self.start_remote_job("Downloading remote preview (gzip)", Task::Preview(path));
        }
        self.view_file(terminal, &path, Group::Viewers)
    }

    fn preview_warning(&mut self, error: &anyhow::Error) -> Result<()> {
        logging::trace(
            Group::Ssh,
            &format!("[VIMDIR-11] Remote preview refused: {error:#}"),
            &self.cwd,
        )?;
        self.view(
            "Remote preview refused".into(),
            format!(
                "Warning: {error:#}\n\nCopy the file locally to view it instead.\n\nEsc to return"
            ),
        );
        Ok(())
    }

    fn open_prepared_preview(&mut self, terminal: &mut Screen) -> Result<()> {
        let prepared = self
            .ready_preview
            .take()
            .context("Remote preview missing")?;
        let result = self.view_file(terminal, &prepared.path, Group::Ssh);
        prepared.remove().with_context(|| match &result {
            Ok(()) => "Preview finished but temporary-file cleanup failed".into(),
            Err(error) => format!("Viewer failed: {error:#}; temporary-file cleanup also failed"),
        })?;
        result
    }

    fn view_file(&mut self, terminal: &mut Screen, path: &Path, group: Group) -> Result<()> {
        logging::trace(group, "READ external pager", path)?;
        if !fs::metadata(path)?.is_file() {
            bail!("Select a regular file to view");
        }
        let (mut command, kind) = if let Some(command) = self.config.viewer_for(path) {
            (command, "Viewer")
        } else {
            (pager_command(path)?, "Pager")
        };
        let program = command.get_program().to_os_string();
        let is_less = Path::new(&program)
            .file_name()
            .is_some_and(|name| name == "less");
        let intro = is_less.then_some(
            "less: q = return to vimdir.\nBinary-file question [y/N] (if asked):\n  y + Enter = view; n + Enter or Enter alone = cancel (default No)."
        );
        let status = self.run_external(terminal, &mut command, ReturnToBrowser::Immediately { intro })
            .with_context(|| format!("{kind} {program:?} failed; check that it is installed and the viewer configuration or PAGER is correct"))?;
        if status.success() {
            return Ok(());
        }
        if is_less && status.code() == Some(1) {
            // less uses status 1 both for declining its binary-file question and
            // for read errors. Report the ambiguity; never claim it was cancelled.
            self.status = "less: file declined or could not be viewed (status 1)".into();
            logging::trace(group, &format!("[VIMDIR-7] {}", self.status), path)?;
            return Ok(());
        }
        bail!("{kind} {program:?} exited with {status}")
    }

    fn help(&mut self, terminal: &mut Screen) -> Result<()> {
        let path = files::temp_dir()?.join(format!(
            "vimdir-help-{}-{}.txt",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::App, "WRITE pager help", &path)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let result = (|| -> Result<()> {
            file.write_all(ui::HELP.as_bytes())?;
            drop(file);
            logging::trace(Group::App, "READ pager help", &path)?;
            let mut command = pager_command(&path)?;
            let program = command.get_program().to_os_string();
            let intro = Path::new(&program)
                .file_name()
                .is_some_and(|name| name == "less")
                .then_some(
                    "vimdir help: / searches, n/N finds next/previous, q returns to vimdir.",
                );
            let status = self.run_external(terminal, &mut command, ReturnToBrowser::Immediately { intro })
                .with_context(|| format!("Help pager {program:?} failed; check PAGER and that the program is installed"))?;
            anyhow::ensure!(
                status.success(),
                "Help pager {program:?} exited with {status}"
            );
            Ok(())
        })();
        logging::trace(Group::App, "REMOVE pager help", &path)?;
        fs::remove_file(&path).with_context(|| match &result {
            Ok(()) => format!("Remove temporary help file {}", path.display()),
            Err(error) => format!(
                "{error:#}; also could not remove help file {}",
                path.display()
            ),
        })?;
        result
    }

    fn confirm_extract(&mut self) -> Result<()> {
        self.visual = None;
        let targets = self.targets();
        if targets.is_empty() {
            bail!("Select an archive file or mark archives to extract");
        }
        self.modal = Some(Modal::Extract {
            targets,
            confirm: false,
        });
        Ok(())
    }

    fn extract_archives(&mut self, terminal: &mut Screen, paths: Vec<PathBuf>) -> Result<()> {
        logging::trace(Group::Archives, "EXTRACT approved", &self.cwd)?;
        for path in &paths {
            logging::trace(Group::Archives, "READ extraction archive", path)?;
        }
        logging::trace(Group::Archives, "WRITE extraction destination", &self.cwd)?;
        let mut command = Command::new("ark");
        command
            .args(["--batch", "--autodestination", "--autosubfolder"])
            .args(&paths);
        let Some(status) = self.run_ark(terminal, &mut command)? else {
            return Ok(());
        };
        if !status.success() {
            bail!("Ark extraction exited with {status}; partial extracted files may remain");
        }
        self.status = "Ark finished · directory refreshed".into();
        Ok(())
    }

    fn open_compression(&mut self) -> Result<()> {
        self.visual = None;
        if self.recursive.is_some() {
            crate::find::validate_sources(&self.targets(), &self.entries)?;
        }
        self.modal = Some(Modal::Compress(Compression::new(
            self.cwd.clone(),
            self.targets(),
        )?));
        Ok(())
    }

    fn run_ark(
        &mut self,
        terminal: &mut Screen,
        command: &mut Command,
    ) -> Result<Option<ExitStatus>> {
        match self.run_external(
            terminal,
            command,
            ReturnToBrowser::Immediately { intro: None },
        ) {
            Ok(status) => Ok(Some(status)),
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                let message = "[VIMDIR-8] Install ark to use archive extraction or compression.";
                logging::error(Group::Archives, message, &self.cwd)?;
                self.view("Ark required".into(), format!("{message}\n\nThe ark executable must be available on PATH.\n\n{error:#}\n\nEsc to return"));
                Ok(None)
            }
            Err(error) => Err(error).context("Could not run Ark"),
        }
    }

    fn compress_files(
        &mut self,
        terminal: &mut Screen,
        dialog: Compression,
        destination: PathBuf,
    ) -> Result<()> {
        let work = WorkArchive::new(&destination)?;
        let result = (|| -> Result<bool> {
            let mut command = Command::new("ark");
            command.arg("--add-to").arg(&work.path);
            logging::trace(Group::Archives, "WRITE archive", &work.path)?;
            for path in &dialog.targets {
                logging::trace(Group::Archives, "READ compression input", path)?;
                // Preserve paths relative to the browser/search root inside archives.
                let name = path
                    .strip_prefix(&dialog.directory)
                    .context("Compression input is outside the browsed directory")?;
                command.arg(Path::new(".").join(name));
            }
            let Some(status) = self.run_ark(terminal, &mut command)? else {
                return Ok(false);
            };
            if !status.success() {
                bail!("Ark compression exited with {status}");
            }
            work.publish(&destination)?;
            Ok(true)
        })();
        if let Err(cleanup_error) = work.remove() {
            return Err(cleanup_error).context(match &result {
                Ok(_) => format!(
                    "Compression output may be at {}; working-folder cleanup failed",
                    destination.display()
                ),
                Err(error) => {
                    format!("Compression failed: {error:#}; working-folder cleanup also failed")
                }
            });
        }
        if result? {
            self.refresh()?;
            self.status = format!("Created archive: {}", destination.display());
        }
        Ok(())
    }

    fn shell_command(&mut self, terminal: &mut Screen, text: &str) -> Result<()> {
        use std::os::unix::{ffi::OsStringExt, fs::OpenOptionsExt};

        // Vimdir macros are literal replacements, not a shell syntax parser.
        // Paths still travel separately as positional arguments, never as code.
        let mut capture = shell_find::Capture::new(text, &self.cwd);
        let mut text = text.replace("$@", "\"$@\"").replace("$1", "\"$1\"");
        if let Some(capture) = &capture {
            text = capture.shell_text(text);
        }
        let handoff = files::temp_dir()?.join(format!(
            "vimdir-shell-{}-{}.shell-cwd",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::App, "WRITE shell cwd handoff", &handoff)?;
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&handoff)?;
        drop(file);
        // A separate file keeps command output intact and preserves newlines in paths.
        // EXIT also runs for failed commands and explicit `exit` in Bash/Zsh/POSIX shells.
        let script = r#"trap 'vimdir_exit_status=$?; trap - EXIT; command pwd -L > "$VIMDIR_CWD_FILE" || exit 125; exit "$vimdir_exit_status"' EXIT
cd -L -- "$VIMDIR_LOGICAL_CWD" || exit
if [ "${VIMDIR_PREVIOUS_CWD+x}" = x ]; then
    OLDPWD=$VIMDIR_PREVIOUS_CWD
    export OLDPWD
fi
if [ -n "${ZSH_VERSION-}" ]; then
    cd() {
        if [ "$#" -eq 1 ] && [ "$1" = - ]; then
            builtin cd -- "$OLDPWD"
        else
            builtin cd "$@"
        fi
    }
fi
vimdir_shell_command=$1
shift
eval "$vimdir_shell_command""#;
        let mut command =
            Command::new(std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into()));
        command
            .arg("-c")
            .arg(script)
            .arg("vimdir-shell")
            .arg(text)
            // input() captured these logical paths when the shell dialog opened.
            // Shift off the command in the script so $1/$@ contain only paths.
            .args(&self.pending)
            .env("VIMDIR_CWD_FILE", &handoff)
            .env("VIMDIR_LOGICAL_CWD", &self.cwd);
        command.env_remove("VIMDIR_PREVIOUS_CWD");
        let previous = self
            .back
            .last()
            .cloned()
            .or_else(|| std::env::var_os("OLDPWD").map(PathBuf::from));
        if let Some(previous) = previous {
            // Zsh resets OLDPWD and keeps a separate internal previous directory.
            // The script restores OLDPWD and makes its `cd -` use that value.
            command.env("VIMDIR_PREVIOUS_CWD", previous);
        }
        logging::trace(Group::App, "RUN shell command in", &self.cwd)?;
        let execution = if let Some(capture) = &mut capture {
            self.run_external(terminal, &mut command, ReturnToBrowser::Finder(capture))
                .map(Some)
        } else {
            self.external(terminal, &mut command).map(|()| None)
        };
        logging::trace(Group::App, "READ shell cwd handoff", &handoff)?;
        let destination = fs::read(&handoff);
        // Clean up even if launching the shell or reading the handoff failed.
        logging::trace(Group::App, "REMOVE shell cwd handoff", &handoff)?;
        fs::remove_file(&handoff)?;
        let mut destination = destination?;
        if let Some(capture) = capture {
            let results = capture.finish(execution?.context("Finder exit status missing")?)?;
            if destination.pop() == Some(b'\n') {
                let destination = PathBuf::from(std::ffi::OsString::from_vec(destination));
                if destination != self.cwd {
                    return self.load(destination, LoadKind::ShellFind(results), String::new());
                }
            }
            self.show_shell_find(results);
            return Ok(());
        }
        if destination.is_empty() {
            execution?;
            bail!(
                "Shell did not report its final directory (requires Bash, Zsh, or a POSIX shell; exec replaces the shell)"
            );
        }
        if destination.pop() != Some(b'\n') {
            bail!("Invalid shell directory handoff");
        }
        let destination = PathBuf::from(std::ffi::OsString::from_vec(destination));
        if destination != self.cwd {
            self.navigate(destination)?;
        }
        execution.map(|_| ())
    }

    fn external(&mut self, terminal: &mut Screen, command: &mut Command) -> Result<()> {
        let status = self.run_external(terminal, command, ReturnToBrowser::AfterEnter)?;
        if !status.success() {
            bail!("Command exited with {status}");
        }
        Ok(())
    }

    fn run_external(
        &mut self,
        terminal: &mut Screen,
        command: &mut Command,
        mut return_to: ReturnToBrowser<'_>,
    ) -> Result<ExitStatus> {
        let local_directory = self.local_cwd().to_path_buf();
        let interrupt = match return_to {
            ReturnToBrowser::Finder(_) => Some(shell_find::InterruptGuard::install()?),
            _ => None,
        };
        disable_raw_mode()?;
        execute!(io::stdout(), LeaveAlternateScreen)?;
        let result = (|| {
            if let ReturnToBrowser::Immediately { intro: Some(intro) } = &return_to {
                writeln!(io::stderr(), "{intro}")?;
                io::stderr().flush()?;
            }
            command
                .current_dir(&local_directory)
                .env("PWD", &local_directory);
            match &mut return_to {
                ReturnToBrowser::Finder(capture) => capture.run(command),
                _ => Ok(command.status()?),
            }
        })();
        let pause = match &mut return_to {
            ReturnToBrowser::Finder(_) | ReturnToBrowser::Immediately { .. } => Ok(()),
            ReturnToBrowser::AfterEnter => (|| -> io::Result<()> {
                eprint!("\nPress Enter to return to vimdir...");
                io::stderr().flush()?;
                let mut line = String::new();
                io::stdin().read_line(&mut line)?;
                Ok(())
            })(),
        };
        // Re-enter the UI even when spawn fails; propagate the concrete error afterward.
        let restore = (|| -> Result<()> {
            enable_raw_mode()?;
            execute!(io::stdout(), EnterAlternateScreen)?;
            terminal.clear()?;
            Ok(())
        })();
        restore?;
        pause?;
        let status = result?;
        if let ReturnToBrowser::Finder(capture) = return_to {
            if interrupt.is_some_and(|guard| guard.interrupted()) {
                capture.interrupt();
            }
            return Ok(status);
        }
        self.refresh()?;
        Ok(status)
    }

    fn history(&mut self, backwards: bool) -> Result<()> {
        let path = if backwards {
            self.back.last()
        } else {
            self.forward.last()
        }
        .cloned();
        let Some(path) = path else {
            return Ok(());
        };
        self.load(
            path,
            if backwards {
                LoadKind::Back
            } else {
                LoadKind::Forward
            },
            String::new(),
        )?;
        Ok(())
    }

    pub fn menu_context(&self) -> menu::Context {
        if self.remote.is_some() {
            return menu::Context::Remote;
        }
        if self.peer.is_some() {
            return menu::Context::ConnectedLocal;
        }
        menu::Context::Local
    }

    fn open_bookmarks(&mut self, purpose: BookmarkPurpose) -> Result<()> {
        let scope = self
            .remote
            .as_ref()
            .map(|remote| remote.bookmark_scope.clone())
            .unwrap_or(BookmarkScope::Local);
        let dialog =
            BookmarkDialog::open(scope, purpose).context("[VIMDIR-13] Load directory bookmarks")?;
        self.visual = None;
        self.modal = Some(Modal::Bookmark(dialog));
        Ok(())
    }

    fn use_bookmark(&mut self, dialog: &mut BookmarkDialog, letter: char) -> Result<()> {
        match dialog.purpose {
            BookmarkPurpose::Save => {
                dialog.store.save(letter, &self.cwd)?;
                self.status = format!("Bookmark {letter} saved: {}", self.cwd.display());
            }
            BookmarkPurpose::Jump => {
                let path = dialog.store.marks.get(&letter).cloned().with_context(|| {
                    format!(
                        "Bookmark {letter} is not set for {}",
                        dialog.store.scope_label()
                    )
                })?;
                self.navigate(path)?;
            }
        }
        Ok(())
    }

    pub fn menu_commands(&self) -> Vec<MenuCommand> {
        MenuCommand::available(self.menu_context())
            .into_iter()
            .filter(|command| match command {
                MenuCommand::FindErrors => self.recursive.is_some(),
                MenuCommand::OneColumn | MenuCommand::TwoColumns => self.recursive.is_none(),
                _ => true,
            })
            .collect()
    }

    pub fn menu_action(&mut self, index: usize, terminal: &mut Screen) -> Result<()> {
        let command = self
            .menu_commands()
            .get(index)
            .copied()
            .context("Command menu cursor is out of range")?;
        match command.binding() {
            MenuBinding::ChangeDirectory => self.input(Action::Goto),
            MenuBinding::RecursiveFind => {
                self.input(Action::Command);
                if let Some(Modal::Input(input)) = &mut self.modal {
                    input.text = "fd ".into();
                }
            }
            MenuBinding::FindErrors => self.find_errors(),
            MenuBinding::Key(key) => return self.key(key, terminal),
        }
        Ok(())
    }

    fn open_tree(&mut self) -> Result<()> {
        if self.remote.is_some() {
            bail!("MCD is available on the local side only");
        }
        self.visual = None;
        self.modal = Some(Modal::Tree {
            tree: Tree::open(&self.cwd, self.hidden)?,
            purpose: TreePurpose::Navigate,
        });
        Ok(())
    }

    fn destination_start(&self, text: &str) -> Result<PathBuf> {
        let mut path = files::logical_path(&self.path(text)?)?;
        if let Some(remote) = &self.remote {
            remote.check_directory(&path)?;
            return Ok(path);
        }
        loop {
            match fs::metadata(&path) {
                Ok(meta) if meta.is_dir() => return Ok(path),
                Ok(_) => {}
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) => {}
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("Read destination {}", path.display()));
                }
            }
            if !path.pop() {
                bail!("No existing parent directory for {text}");
            }
        }
    }

    fn open_destination_tree(&mut self, mut input: InputDialog) -> Result<()> {
        let result = self
            .destination_start(&input.text)
            .and_then(|path| Tree::open(&path, self.hidden));
        match result {
            Ok(tree) => {
                self.modal = Some(Modal::Tree {
                    tree,
                    purpose: TreePurpose::Destination(input),
                })
            }
            Err(err) => {
                input.error = format!("[VIMDIR-2] {err:#}");
                logging::error(self.operation_group(Group::Files), &input.error, &self.cwd)?;
                self.modal = Some(Modal::Input(input));
            }
        }
        Ok(())
    }

    fn open_destination_browser(&mut self, mut input: InputDialog) -> Result<()> {
        let result = self.destination_start(&input.text).and_then(|path| {
            let mut browser = Self::new(path, self.config.clone());
            browser.hidden = self.hidden;
            browser.sort = self.sort;
            browser.reverse = self.reverse;
            browser.columns = self.columns;
            if let Some(remote) = &self.remote {
                browser.remote = Some(remote.clone());
                browser.reader = Reader::remote();
                browser.columns = 1;
            }
            browser.refresh()?;
            browser.status =
                "Enter opens folders · ' bookmarks · m saves bookmark · F9 uses directory".into();
            Ok(browser)
        });
        match result {
            Ok(browser) => {
                self.modal = Some(Modal::DirectoryPicker(DirectoryPicker {
                    browser: Box::new(browser),
                    input,
                    focus: PickerFocus::Files,
                }))
            }
            Err(err) => {
                input.error = format!("[VIMDIR-4] {err:#}");
                logging::error(self.operation_group(Group::Files), &input.error, &self.cwd)?;
                self.modal = Some(Modal::Input(input));
            }
        }
        Ok(())
    }

    pub fn mode_label(&self) -> &'static str {
        match &self.modal {
            Some(Modal::FindNoHits) => "WARNING",
            Some(Modal::Bookmark(_)) => "BOOKMARKS",
            Some(Modal::Connect(_)) => "INPUT",
            Some(Modal::Transfer(_)) => "COPY CONFIRM",
            Some(Modal::Overwrite(_)) => "OVERWRITE",
            Some(Modal::Sync(_)) => "RSYNC",
            Some(Modal::DirectoryPicker(picker))
                if matches!(picker.browser.modal, Some(Modal::Search { .. })) =>
            {
                "DEST SEARCH"
            }
            Some(Modal::DirectoryPicker(_)) => "DESTINATION",
            Some(Modal::Compress(_)) => "COMPRESS",
            Some(Modal::Search { .. }) => "SEARCH",
            Some(Modal::Input(input)) => match input.action {
                Action::Command => "COMMAND",
                Action::Shell => "SHELL",
                _ => "INPUT",
            },
            Some(Modal::Tree { tree, .. }) if tree.searching() => "TREE SEARCH",
            Some(Modal::Tree { .. }) => "TREE",
            Some(
                Modal::Delete { .. }
                | Modal::CrossFilesystemMove { .. }
                | Modal::Extract { .. }
                | Modal::CloseRemote { .. },
            ) => "CONFIRM",
            Some(Modal::View { .. }) => "VIEW",
            Some(Modal::Menu { .. }) => "MENU",
            None if self.visual.is_some() => "VISUAL",
            None if self.pending_g => "NORMAL g",
            None if self.recursive.is_some() => "FIND",
            None => "NORMAL",
        }
    }

    fn command(&mut self, text: &str, terminal: &mut Screen) -> Result<()> {
        let text = text.trim_start();
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        let name = &text[..end];
        let argument = text[end..].trim();
        if self.find_scanning() && name != "fd" && name != "q" {
            bail!("Find is scanning; press Esc to stop before file actions");
        }
        if name == "rsync" {
            if !argument.is_empty() {
                bail!(":rsync does not accept arguments; highlight a directory in each pane");
            }
            if self.peer.is_none() {
                bail!(":rsync requires an active SSH/SFTP connection");
            }
            if self.busy() {
                bail!("Wait for both directories to finish loading");
            }
            return self.confirm_sync();
        }
        if name == "ssh" {
            if self.peer.is_some() {
                bail!("Already connected; press s to disconnect before :ssh");
            }
            let mut prompt = ConnectionPrompt::load()?;
            self.visual = None;
            if argument.is_empty() {
                self.modal = Some(Modal::Connect(prompt));
                return Ok(());
            }
            // SSH uses the prompt's word parser, preserving quoted remote paths.
            prompt.text = argument.into();
            prompt.cursor = prompt.text.len();
            return self.submit_connection(terminal, prompt);
        }
        // Colon arguments are literal paths, optionally enclosed in matching quotes.
        // They are never evaluated as shell code.
        let argument = if let Some(quote @ ('\'' | '"')) = argument.chars().next() {
            if argument.len() < 2 || !argument.ends_with(quote) {
                bail!("Unclosed quoted path for :{name}");
            }
            &argument[quote.len_utf8()..argument.len() - quote.len_utf8()]
        } else {
            argument
        };
        match name {
            "fd" => self.start_find(crate::find::Pattern::parse(argument)?),
            "cd" => {
                let path = self.path(if argument.is_empty() { "~" } else { argument })?;
                self.navigate(path)
            }
            "mkdir" => {
                if argument.is_empty() {
                    bail!(":mkdir requires a directory name");
                }
                let path = self.path(argument)?;
                if self.remote.is_some() {
                    return self.start_remote_job("Creating remote directory", Task::Mkdir(path));
                }
                logging::trace(Group::Files, "WRITE mkdir", &path)?;
                fs::create_dir(&path)?;
                self.refresh()?;
                self.status = format!("Created directory: {}", path.display());
                Ok(())
            }
            "q" if argument.is_empty() => {
                self.quit_or_close_remote();
                Ok(())
            }
            "q" => bail!(":q does not accept arguments"),
            _ => bail!(
                "Unknown vimdir command :{name}; supported commands: cd, mkdir, fd, ssh, rsync, q"
            ),
        }
    }

    fn start_search(&mut self) {
        self.visual = None;
        if self.limited || self.search_results {
            self.search_snapshot = Some(SearchSnapshot {
                entries: self.entries.clone(),
                limited: self.limited,
                results: self.search_results,
            });
        }
        self.modal = Some(Modal::Search {
            original_search: std::mem::take(&mut self.search),
            original_cursor: self.cursor,
            matched: true,
        });
        self.status = "Type to search · Enter accepts · Esc cancels".into();
    }

    fn update_visual_selection(&mut self) {
        let Some(visual) = &self.visual else {
            return;
        };
        self.selected = visual.before.clone();
        let first = visual.anchor.min(self.cursor);
        let last = visual.anchor.max(self.cursor);
        for entry in self
            .entries
            .iter()
            .take(last + 1)
            .skip(first)
            .filter(|e| !e.parent)
        {
            self.selected.insert(entry.path.clone());
        }
    }

    fn key(&mut self, key: KeyEvent, terminal: &mut Screen) -> Result<()> {
        if key.kind == KeyEventKind::Release {
            return Ok(());
        }
        if key.code == K::Char('z') && key.modifiers.contains(M::CONTROL) {
            return self.suspend(terminal);
        }
        if let Some(job) = &self.job
            && !matches!(self.modal, Some(Modal::Overwrite(_)))
        {
            if key.code == K::Esc {
                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                self.status = "Cancelling remote operation".into();
            }
            return Ok(());
        }
        if self.modal.is_none() && self.find_scanning() {
            if key.code == K::Esc {
                self.stop_find();
                return Ok(());
            }
            let navigation = matches!(
                key.code,
                K::Up
                    | K::Down
                    | K::Left
                    | K::Right
                    | K::PageUp
                    | K::PageDown
                    | K::Home
                    | K::End
                    | K::Char('j' | 'k' | 'h' | 'l' | 'g' | 'G' | ':' | 'q')
                    | K::F(1)
                    | K::F(12)
                    | K::Tab
            ) || (key.modifiers.contains(M::CONTROL)
                && matches!(key.code, K::Char('q' | 'u' | 'd')));
            if !navigation {
                self.status = "Find is scanning · Esc stops and keeps results".into();
                return Ok(());
            }
        }
        if self.peer.is_some() && self.modal.is_none() {
            if matches!(key.code, K::Char('q' | 's'))
                && !key.modifiers.intersects(M::CONTROL | M::ALT)
            {
                self.quit_or_close_remote();
                return Ok(());
            }
            if key.code == K::Tab {
                let mut peer = self.peer.take().unwrap();
                std::mem::swap(self, &mut peer);
                self.peer = Some(peer);
                return Ok(());
            }
            if !self.busy()
                && matches!(key.code, K::Char('c') | K::Insert)
                && !key.modifiers.contains(M::CONTROL)
            {
                return self.confirm_transfer();
            }
            if !self.busy()
                && key.code == K::Char('R')
                && !key.modifiers.intersects(M::CONTROL | M::ALT)
            {
                return self.confirm_sync();
            }
        }
        if self.remote.is_some()
            && self.modal.is_none()
            && (key.code == K::F(4)
                || (!key.modifiers.intersects(M::ALT | M::CONTROL)
                    && matches!(key.code, K::Char('!' | 'C' | 'x'))))
        {
            self.status = "This action is available on the local side only".into();
            return Ok(());
        }
        // Search editing can supersede its own read. Other pending listings expose
        // no actionable entries; Esc cancels without changing cwd or history.
        if self.busy()
            && !matches!(
                self.modal,
                Some(Modal::Search { .. })
                    | Some(Modal::DirectoryPicker(_))
                    | Some(Modal::CloseRemote { .. })
            )
        {
            match key.code {
                K::Esc => {
                    self.reader.cancel();
                    self.loading = None;
                    if let Some(snapshot) = self.search_snapshot.take() {
                        self.entries = snapshot.entries;
                        self.limited = snapshot.limited;
                        self.search_results = snapshot.results;
                        self.search.clear();
                    }
                    self.status = "Directory read cancelled".into();
                }
                K::Char('q') if self.modal.is_none() => self.quit = true,
                K::Char('q') if key.modifiers.contains(M::CONTROL) => self.quit = true,
                _ => {}
            }
            return Ok(());
        }
        if let Some(modal) = self.modal.take() {
            match modal {
                Modal::FindNoHits => {
                    if matches!(key.code, K::Enter | K::Esc | K::Char(' ')) {
                        self.restore_find();
                        return self.refresh();
                    }
                    self.modal = Some(Modal::FindNoHits);
                }
                Modal::Bookmark(mut dialog) => {
                    if key.code == K::Esc {
                        return Ok(());
                    }
                    let letters = dialog.letters();
                    let last = letters.len().saturating_sub(1);
                    let chosen = match key.code {
                        K::Char(letter @ 'a'..='z')
                            if !key.modifiers.intersects(M::ALT | M::CONTROL) =>
                        {
                            Some(letter)
                        }
                        K::Enter => letters.get(dialog.cursor).copied(),
                        K::Delete => {
                            match dialog.remove_selected() {
                                Ok(letter) => dialog.error = format!("Bookmark {letter} deleted"),
                                Err(error) => {
                                    dialog.error = format!("[VIMDIR-13] {error:#}");
                                    logging::error(Group::Bookmarks, &dialog.error, &self.cwd)?;
                                }
                            }
                            None
                        }
                        K::Up => {
                            dialog.cursor = dialog.cursor.saturating_sub(1);
                            None
                        }
                        K::Down => {
                            dialog.cursor = (dialog.cursor + 1).min(last);
                            None
                        }
                        K::Home => {
                            dialog.cursor = 0;
                            None
                        }
                        K::End => {
                            dialog.cursor = last;
                            None
                        }
                        K::PageUp => {
                            dialog.cursor = dialog.cursor.saturating_sub(
                                terminal.size()?.height.saturating_sub(8).clamp(1, 26) as usize,
                            );
                            None
                        }
                        K::PageDown => {
                            dialog.cursor = (dialog.cursor
                                + terminal.size()?.height.saturating_sub(8).clamp(1, 26) as usize)
                                .min(last);
                            None
                        }
                        _ => None,
                    };
                    if let Some(letter) = chosen {
                        match self.use_bookmark(&mut dialog, letter) {
                            Ok(()) => return Ok(()),
                            Err(error) => {
                                dialog.error = format!("[VIMDIR-13] {error:#}");
                                logging::error(Group::Bookmarks, &dialog.error, &self.cwd)?;
                            }
                        }
                    }
                    self.modal = Some(Modal::Bookmark(dialog));
                }
                Modal::Connect(mut prompt) => {
                    match key.code {
                        K::Esc => return Ok(()),
                        K::Enter => return self.submit_connection(terminal, prompt),
                        _ => prompt.edit(key),
                    }
                    self.modal = Some(Modal::Connect(prompt));
                }
                Modal::CloseRemote { mut confirm } => {
                    match key.code {
                        K::Enter if confirm => return self.disconnect_remote(),
                        K::Enter | K::Esc => {
                            self.status = "Remote close cancelled".into();
                            return Ok(());
                        }
                        K::Char('y' | 'Y') => confirm = true,
                        K::Char('n' | 'N') => confirm = false,
                        K::Left | K::Right | K::Char('h' | 'l') | K::Tab | K::BackTab => {
                            confirm = !confirm
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::CloseRemote { confirm });
                }
                Modal::Transfer(mut transfer) => {
                    match key.code {
                        K::Esc => {
                            self.status = "Copy cancelled".into();
                            return Ok(());
                        }
                        K::Enter if transfer.confirm => {
                            return self.start_remote_job("Copying", Task::Copy(transfer));
                        }
                        K::Enter => {
                            self.status = "Copy cancelled".into();
                            return Ok(());
                        }
                        K::Char('y' | 'Y') => transfer.confirm = true,
                        K::Char('n' | 'N') => transfer.confirm = false,
                        K::Tab | K::Left | K::Right | K::Char('h' | 'l') | K::BackTab => {
                            transfer.confirm = !transfer.confirm
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Transfer(transfer));
                }
                Modal::Overwrite(mut prompt) => {
                    let count = OverwriteChoice::OPTIONS.len();
                    match key.code {
                        K::Esc => {
                            if let Some(job) = &self.job {
                                job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                            }
                            self.status = "Cancelling remote operation".into();
                            return Ok(());
                        }
                        K::Enter => {
                            // The worker may already have been cancelled.
                            let _ = prompt.reply.send(OverwriteChoice::OPTIONS[prompt.cursor].0);
                            return Ok(());
                        }
                        K::Char('y' | 'Y') => prompt.cursor = 0,
                        K::Char('n' | 'N') => prompt.cursor = 1,
                        K::Char('a' | 'A') => prompt.cursor = 2,
                        K::Char('0') => prompt.cursor = 3,
                        K::Tab | K::Right | K::Char('l') => {
                            prompt.cursor = (prompt.cursor + 1) % count
                        }
                        K::BackTab | K::Left | K::Char('h') => {
                            prompt.cursor = (prompt.cursor + count - 1) % count;
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Overwrite(prompt));
                }
                Modal::Sync(mut dialog) => {
                    match key.code {
                        K::Esc => return Ok(()),
                        K::Up | K::BackTab => dialog.cursor = (dialog.cursor + 7) % 8,
                        K::Down | K::Tab => dialog.cursor = (dialog.cursor + 1) % 8,
                        K::Left | K::Right | K::Char(' ') | K::Enter if dialog.cursor < 5 => {
                            match dialog.cursor {
                                0 => {
                                    dialog.direction = if dialog.direction == Direction::Upload {
                                        Direction::Download
                                    } else {
                                        Direction::Upload
                                    }
                                }
                                1 => dialog.archive = !dialog.archive,
                                2 => dialog.update = !dialog.update,
                                3 => dialog.compress = !dialog.compress,
                                4 => dialog.delete = !dialog.delete,
                                _ => unreachable!(),
                            }
                        }
                        K::Enter if dialog.cursor == 7 => return Ok(()),
                        K::Enter => {
                            let preview = dialog.cursor == 5;
                            let remote = self.connection()?;
                            let mut command = remote.rsync(
                                &dialog,
                                if preview {
                                    SyncRun::Preview
                                } else {
                                    SyncRun::Apply
                                },
                            )?;
                            logging::trace(
                                Group::Ssh,
                                &format!(
                                    "{} rsync {}",
                                    if preview { "PREVIEW" } else { "WRITE" },
                                    remote.host
                                ),
                                &dialog.remote,
                            )?;
                            logging::trace(
                                Group::Ssh,
                                "READ/WRITE rsync local directory",
                                &dialog.local,
                            )?;
                            let status = self
                                .run_external(
                                    terminal,
                                    &mut command,
                                    if preview {
                                        ReturnToBrowser::AfterEnter
                                    } else {
                                        ReturnToBrowser::Immediately { intro: None }
                                    },
                                )
                                .context("Could not run rsync; install it locally and remotely")?;
                            if let Some(peer) = &mut self.peer {
                                peer.refresh()?;
                            }
                            if !status.success() {
                                bail!("rsync exited with {status}; partial changes may remain");
                            }
                            if preview {
                                self.modal = Some(Modal::Sync(dialog));
                            }
                            self.status = if preview {
                                "Rsync preview complete"
                            } else {
                                "Rsync complete"
                            }
                            .into();
                            return Ok(());
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Sync(dialog));
                }
                Modal::Compress(mut dialog) => {
                    match key.code {
                        K::Esc => {
                            self.status = "Compression cancelled".into();
                            return Ok(());
                        }
                        K::Tab => dialog.focus = dialog.focus.next(),
                        K::BackTab => dialog.focus = dialog.focus.previous(),
                        K::Up => {
                            dialog.focus = match dialog.focus {
                                CompressionFocus::Format | CompressionFocus::Name => {
                                    CompressionFocus::Format
                                }
                                CompressionFocus::Ok | CompressionFocus::Cancel => {
                                    CompressionFocus::Name
                                }
                            };
                        }
                        K::Down => {
                            dialog.focus = match dialog.focus {
                                CompressionFocus::Format => CompressionFocus::Name,
                                CompressionFocus::Name => CompressionFocus::Ok,
                                CompressionFocus::Ok | CompressionFocus::Cancel => dialog.focus,
                            };
                        }
                        K::Left if dialog.focus == CompressionFocus::Format => {
                            dialog.format = (dialog.format + FORMATS.len() - 1) % FORMATS.len();
                            dialog.error.clear();
                        }
                        K::Right if dialog.focus == CompressionFocus::Format => {
                            dialog.format = (dialog.format + 1) % FORMATS.len();
                            dialog.error.clear();
                        }
                        K::Left | K::Right
                            if matches!(
                                dialog.focus,
                                CompressionFocus::Ok | CompressionFocus::Cancel
                            ) =>
                        {
                            dialog.focus = if key.code == K::Left {
                                CompressionFocus::Ok
                            } else {
                                CompressionFocus::Cancel
                            };
                        }
                        K::Enter if dialog.focus == CompressionFocus::Cancel => {
                            self.status = "Compression cancelled".into();
                            return Ok(());
                        }
                        K::Enter => match dialog.validate_destination() {
                            Ok(destination) => {
                                return self.compress_files(terminal, dialog, destination);
                            }
                            Err(error) => dialog.error = format!("{error:#}"),
                        },
                        K::Backspace if dialog.focus == CompressionFocus::Name => {
                            dialog.name.pop();
                            dialog.error.clear();
                        }
                        K::Char('u')
                            if key.modifiers.contains(M::CONTROL)
                                && dialog.focus == CompressionFocus::Name =>
                        {
                            dialog.name.clear();
                            dialog.error.clear();
                        }
                        K::Char(c)
                            if dialog.focus == CompressionFocus::Name
                                && !key.modifiers.intersects(M::CONTROL | M::ALT) =>
                        {
                            dialog.name.push(c);
                            dialog.error.clear();
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Compress(dialog));
                }
                Modal::Extract {
                    targets,
                    mut confirm,
                } => {
                    match key.code {
                        K::Enter if confirm => return self.extract_archives(terminal, targets),
                        K::Enter | K::Esc => {
                            logging::trace(Group::Archives, "EXTRACT cancelled", &self.cwd)?;
                            self.status = "Extraction cancelled".into();
                            return Ok(());
                        }
                        K::Char('y' | 'Y') => confirm = true,
                        K::Char('n' | 'N') => confirm = false,
                        K::Left | K::Right | K::Char('h' | 'l') | K::Tab | K::BackTab => {
                            confirm = !confirm
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Extract { targets, confirm });
                }
                Modal::CrossFilesystemMove {
                    plan,
                    input,
                    mut confirm,
                } => {
                    match key.code {
                        K::Esc => {
                            logging::trace(Group::Files, "CROSS-FS move cancelled", &self.cwd)?;
                            self.modal = Some(Modal::Input(input));
                            return Ok(());
                        }
                        K::Enter => {
                            if confirm {
                                logging::trace(
                                    Group::Files,
                                    &format!("CROSS-FS move approved: {} entries", plan.len()),
                                    &self.cwd,
                                )?;
                                return self.move_plan(
                                    plan,
                                    input,
                                    MoveAuthorization::CopyAndRemoveAllowed,
                                );
                            }
                            logging::trace(Group::Files, "CROSS-FS move cancelled", &self.cwd)?;
                            self.modal = Some(Modal::Input(input));
                            return Ok(());
                        }
                        K::Left | K::Right | K::Char('h' | 'l') | K::Tab | K::BackTab => {
                            confirm = !confirm
                        }
                        K::Char('y' | 'Y') => confirm = true,
                        K::Char('n' | 'N') => confirm = false,
                        _ => {}
                    }
                    self.modal = Some(Modal::CrossFilesystemMove {
                        plan,
                        input,
                        confirm,
                    });
                }
                Modal::DirectoryPicker(mut picker) => {
                    let result = picker.key(key, terminal);
                    match result {
                        Ok(PickerCommand::Cancel) => {
                            self.modal = Some(Modal::Input(picker.input));
                            return Ok(());
                        }
                        Ok(PickerCommand::Choose) => {
                            match picker.input.set_directory(&picker.browser.cwd) {
                                Ok(()) => {
                                    self.modal = Some(Modal::Input(picker.input));
                                    return Ok(());
                                }
                                Err(err) => picker.browser.status = format!("[VIMDIR-4] {err:#}"),
                            }
                        }
                        Ok(PickerCommand::Stay) => {}
                        Err(err) => picker.browser.status = format!("[VIMDIR-4] {err:#}"),
                    }
                    if picker.browser.status.starts_with("[VIMDIR-4]") {
                        logging::error(Group::Files, &picker.browser.status, &picker.browser.cwd)?;
                    }
                    self.modal = Some(Modal::DirectoryPicker(picker));
                }
                Modal::Search {
                    original_search,
                    original_cursor,
                    mut matched,
                } => {
                    match key.code {
                        K::Esc | K::Backspace if key.code == K::Esc || self.search.is_empty() => {
                            self.reader.cancel();
                            self.loading = None;
                            if let Some(snapshot) = self.search_snapshot.take() {
                                self.entries = snapshot.entries;
                                self.limited = snapshot.limited;
                                self.search_results = snapshot.results;
                            }
                            self.search = original_search;
                            self.cursor = original_cursor;
                            self.status = "Search cancelled".into();
                            return Ok(());
                        }
                        K::Enter => {
                            if self.search_results && !self.busy() {
                                matched = self.entries.iter().any(|e| !e.parent);
                            }
                            self.status = if matched {
                                "Search accepted · n/N next/previous match".into()
                            } else {
                                format!("No match: {}", self.search)
                            };
                            return Ok(());
                        }
                        K::Backspace => {
                            self.search.pop();
                        }
                        K::Char('u') if key.modifiers.contains(M::CONTROL) => self.search.clear(),
                        K::Char(c) if !key.modifiers.intersects(M::CONTROL | M::ALT) => {
                            self.search.push(c)
                        }
                        _ => {}
                    }
                    if self.search_snapshot.is_some() {
                        self.search_results = !self.search.is_empty();
                        self.load(self.cwd.clone(), LoadKind::Search, self.search.clone())?;
                        matched = true;
                    } else if self.search.is_empty() {
                        matched = true;
                        self.cursor = original_cursor;
                        self.status = "Search cleared".into();
                    } else {
                        matched = self.find_first();
                        if !matched {
                            self.cursor = original_cursor;
                        }
                    }
                    self.modal = Some(Modal::Search {
                        original_search,
                        original_cursor,
                        matched,
                    });
                }
                Modal::Delete {
                    action,
                    targets,
                    mut confirm,
                } => {
                    match key.code {
                        K::Esc => {
                            self.status = "Deletion cancelled".into();
                            return Ok(());
                        }
                        K::Enter => {
                            if confirm {
                                return self.delete(targets, action);
                            }
                            self.status = "Deletion cancelled".into();
                            return Ok(());
                        }
                        K::Left | K::Right | K::Char('h' | 'l') | K::Tab | K::BackTab => {
                            confirm = !confirm
                        }
                        K::Char('y' | 'Y') => confirm = true,
                        K::Char('n' | 'N') => confirm = false,
                        _ => {}
                    }
                    self.modal = Some(Modal::Delete {
                        action,
                        targets,
                        confirm,
                    });
                }
                Modal::Tree {
                    mut tree,
                    mut purpose,
                } => {
                    let result = tree.key(key, self.rows);
                    match result {
                        Ok(TreeCommand::Cancel) => {
                            if let TreePurpose::Destination(input) = purpose {
                                self.modal = Some(Modal::Input(input));
                            }
                            return Ok(());
                        }
                        Ok(TreeCommand::Choose(path)) => match &mut purpose {
                            TreePurpose::Navigate => match self.navigate(path) {
                                Ok(()) => return Ok(()),
                                Err(err) => tree.message = format!("[VIMDIR-2] {err:#}"),
                            },
                            TreePurpose::Destination(input) => match input.set_directory(&path) {
                                Ok(()) => {
                                    let TreePurpose::Destination(input) = purpose else {
                                        unreachable!()
                                    };
                                    self.modal = Some(Modal::Input(input));
                                    return Ok(());
                                }
                                Err(err) => tree.message = format!("[VIMDIR-2] {err:#}"),
                            },
                        },
                        Ok(TreeCommand::Stay) => {}
                        Err(err) => tree.message = format!("[VIMDIR-2] {err:#}"),
                    }
                    if tree.message.starts_with("[VIMDIR-2]") {
                        logging::error(
                            Group::Navigation,
                            &tree.message,
                            &tree.nodes[tree.cursor].path,
                        )?;
                    }
                    self.modal = Some(Modal::Tree { tree, purpose });
                }
                Modal::Input(mut input) => {
                    input.error.clear();
                    match key.code {
                        K::Esc => return Ok(()),
                        K::Enter => {
                            if let Some(index) = input.bookmark_cursor {
                                let path = input.bookmarks[index].1.clone();
                                input.set_directory(&path)?;
                            }
                            return self.submit(input, terminal);
                        }
                        K::Tab | K::BackTab if !input.bookmarks.is_empty() => {
                            let count = input.bookmarks.len() + 1;
                            let focus = input.bookmark_cursor.map_or(0, |index| index + 1);
                            let next = if key.code == K::Tab {
                                (focus + 1) % count
                            } else {
                                (focus + count - 1) % count
                            };
                            input.bookmark_cursor = next.checked_sub(1);
                        }
                        K::Up if input.bookmark_cursor.is_some() => {
                            input.bookmark_cursor = input.bookmark_cursor.unwrap().checked_sub(1);
                        }
                        K::Down if input.bookmark_cursor.is_some() => {
                            input.bookmark_cursor = Some(
                                (input.bookmark_cursor.unwrap() + 1).min(input.bookmarks.len() - 1),
                            );
                        }
                        K::F(9)
                            if matches!(input.action, Action::Move)
                                || (self.peer.is_none()
                                    && matches!(input.action, Action::Copy)) =>
                        {
                            return self.open_destination_browser(input);
                        }
                        K::F(10)
                            if self.remote.is_none()
                                && (self.peer.is_none()
                                    || matches!(input.action, Action::Move))
                                && matches!(input.action, Action::Copy | Action::Move) =>
                        {
                            return self.open_destination_tree(input);
                        }
                        K::Backspace if input.bookmark_cursor.is_none() => {
                            input.text.pop();
                        }
                        K::Char('u')
                            if input.bookmark_cursor.is_none()
                                && key.modifiers.contains(M::CONTROL) =>
                        {
                            input.text.clear()
                        }
                        K::Char(c)
                            if input.bookmark_cursor.is_none()
                                && !key.modifiers.intersects(M::CONTROL | M::ALT) =>
                        {
                            input.text.push(c)
                        }
                        _ => {}
                    }
                    self.modal = Some(Modal::Input(input));
                }
                Modal::View {
                    title,
                    text,
                    mut offset,
                } => {
                    let max = text
                        .lines()
                        .count()
                        .saturating_sub(1)
                        .min(u16::MAX as usize) as u16;
                    match key.code {
                        K::Esc | K::F(3) | K::Char('q') => return Ok(()),
                        K::Down | K::Char('j') => offset = offset.saturating_add(1).min(max),
                        K::Up | K::Char('k') => offset = offset.saturating_sub(1),
                        K::PageDown | K::Char(' ') => {
                            offset = offset.saturating_add(self.rows as u16).min(max)
                        }
                        K::PageUp => offset = offset.saturating_sub(self.rows as u16),
                        K::Home | K::Char('g') => offset = 0,
                        K::End | K::Char('G') => offset = max,
                        _ => {}
                    }
                    self.modal = Some(Modal::View {
                        title,
                        text,
                        offset,
                    });
                }
                Modal::Menu { mut cursor } => {
                    let count = self.menu_commands().len();
                    let page = terminal.size()?.height.saturating_sub(4).max(1) as usize;
                    match key.code {
                        K::Esc | K::F(12) => return Ok(()),
                        K::Down | K::Char('j') => cursor = (cursor + 1) % count,
                        K::Up | K::Char('k') => cursor = (cursor + count - 1) % count,
                        K::Home | K::Char('g') => cursor = 0,
                        K::End | K::Char('G') => cursor = count - 1,
                        K::PageDown => cursor = (cursor + page).min(count - 1),
                        K::PageUp => cursor = cursor.saturating_sub(page),
                        K::Enter => return self.menu_action(cursor, terminal),
                        _ => {}
                    }
                    self.modal = Some(Modal::Menu { cursor });
                }
            }
            return Ok(());
        }
        if self.pending_g {
            self.pending_g = false;
            if key.code == K::Char('g') && !key.modifiers.intersects(M::ALT | M::CONTROL) {
                self.cursor = 0;
                self.update_visual_selection();
                return Ok(());
            }
        }
        if key.modifiers.contains(M::ALT) {
            match key.code {
                K::Char('x' | 'X') => self.quit = true,
                K::Char('c' | 'C') => self.input(Action::Copy),
                K::Char('m' | 'M') => self.input(Action::Move),
                K::Char('d' | 'D') => self.confirm_delete(DeleteAction::Trash)?,
                K::Char('r' | 'R') => self.input(Action::Rename),
                K::Char('v' | 'V') => self.viewer(terminal)?,
                K::Char('z' | 'Z') => {
                    self.hidden = !self.hidden;
                    self.refresh()?;
                }
                K::Char('n' | 'N') => {
                    self.sort = Sort::Name;
                    self.refresh()?;
                }
                K::Char('e' | 'E') => {
                    self.sort = Sort::Extension;
                    self.refresh()?;
                }
                K::Char('s' | 'S') => {
                    self.sort = Sort::Size;
                    self.refresh()?;
                }
                K::Char('t' | 'T') => {
                    self.sort = Sort::Modified;
                    self.refresh()?;
                }
                K::Char('-') => {
                    self.reverse = !self.reverse;
                    self.refresh()?;
                }
                K::Char('u' | 'U') => self.toggle_all(),
                K::Char(c @ ('1' | '2')) if self.peer.is_none() && self.recursive.is_none() => {
                    self.columns = c.to_digit(10).unwrap() as usize
                }
                _ => {}
            }
            return Ok(());
        }
        if key.modifiers.contains(M::CONTROL) {
            match key.code {
                K::Char('q') => self.quit = true,
                K::Char('a') => self.toggle_all(),
                K::Char('u') => {
                    self.cursor = self.cursor.saturating_sub((self.rows / 2).max(1));
                    self.update_visual_selection();
                }
                K::Char('d') => {
                    self.cursor = (self.cursor + (self.rows / 2).max(1))
                        .min(self.entries.len().saturating_sub(1));
                    self.update_visual_selection();
                }
                K::Char('l') => {
                    self.find_match(SearchDirection::Forward);
                    self.update_visual_selection();
                }
                K::Char('h') => {
                    self.hidden = !self.hidden;
                    self.refresh()?;
                }
                K::Char('r') => self.refresh()?,
                _ => {}
            }
            return Ok(());
        }
        let last = self.entries.len().saturating_sub(1);
        match key.code {
            K::Char('s') => {
                let prompt = ConnectionPrompt::load()?;
                self.visual = None;
                self.modal = Some(Modal::Connect(prompt));
            }
            K::Up | K::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            K::Down | K::Char('j') => self.cursor = (self.cursor + 1).min(last),
            K::Left | K::Char('h') => {
                if let Some(view) = &mut self.recursive {
                    view.horizontal = view.horizontal.saturating_sub(8);
                } else {
                    self.cursor = self.cursor.saturating_sub(self.rows);
                }
            }
            K::Right | K::Char('l') => {
                if let Some(view) = &mut self.recursive {
                    view.horizontal = view.horizontal.saturating_add(8);
                } else {
                    self.cursor = (self.cursor + self.rows).min(last);
                }
            }
            K::PageUp => self.cursor = self.cursor.saturating_sub(self.rows * self.columns),
            K::PageDown => self.cursor = (self.cursor + self.rows * self.columns).min(last),
            K::Home => self.cursor = 0,
            K::End | K::Char('G') => self.cursor = last,
            K::Char('g') => self.pending_g = true,
            K::Char('H') => self.history(true)?,
            K::Char('L') => self.history(false)?,
            K::Char('n') => self.find_match(SearchDirection::Forward),
            K::Char('N') => self.find_match(SearchDirection::Backward),
            K::Char('c') => self.input(Action::Copy),
            K::Char('C') => self.open_compression()?,
            K::Char('M') => self.input(Action::Move),
            K::Char('m') => self.open_bookmarks(BookmarkPurpose::Save)?,
            K::Char('\'') => self.open_bookmarks(BookmarkPurpose::Jump)?,
            K::Char('r') => self.input(Action::Rename),
            K::Char('x') => self.confirm_extract()?,
            K::Char('d') => self.confirm_delete(DeleteAction::Trash)?,
            K::Char('D') => self.confirm_delete(DeleteAction::Permanent)?,
            K::Char('q') => self.quit_or_close_remote(),
            K::Char('v') => {
                if self.visual.is_some() {
                    self.visual = None;
                } else {
                    self.visual = Some(VisualSelection {
                        anchor: self.cursor,
                        before: self.selected.clone(),
                    });
                }
            }
            K::Enter => {
                if self.recursive.is_some() {
                    return self.reveal_find_hit();
                }
                if let Some(entry) = self.entries.get(self.cursor) {
                    if entry.directory {
                        self.navigate(entry.path.clone())?;
                    } else {
                        self.viewer(terminal)?;
                    }
                }
            }
            K::Char('.') => {
                self.hidden = !self.hidden;
                self.refresh()?;
            }
            K::Backspace => {
                if let Some(parent) = self.cwd.parent() {
                    self.navigate(parent.to_path_buf())?;
                }
            }
            K::Char('\\') => self.navigate(PathBuf::from("/"))?,
            K::Char('~' | '|') => {
                let path = self.path("~")?;
                self.navigate(path)?;
            }
            K::Char(' ') => {
                self.visual = None;
                if let Some(entry) = self.entries.get(self.cursor).filter(|e| !e.parent) {
                    if !self.selected.remove(&entry.path) {
                        self.selected.insert(entry.path.clone());
                    }
                    self.cursor = (self.cursor + 1).min(last);
                }
            }
            K::Char('*') => self.invert(),
            K::Char('+') => self.input(Action::Select),
            K::Char('-') => self.input(Action::Deselect),
            K::Char('/') => self.start_search(),
            K::Char(':') => self.input(Action::Command),
            K::Char('!') => self.input(Action::Shell),
            K::Insert => self.input(Action::Copy),
            K::Delete if key.modifiers.contains(M::SHIFT) => {
                self.confirm_delete(DeleteAction::Permanent)?
            }
            K::Delete | K::F(8) => self.confirm_delete(DeleteAction::Trash)?,
            K::F(1) => self.help(terminal)?,
            K::F(2) => self.input(Action::Rename),
            K::F(3) => self.viewer(terminal)?,
            K::F(4) => {
                if let Some(entry) = self.entries.get(self.cursor).filter(|e| !e.directory) {
                    let editor = std::env::var_os("EDITOR").unwrap_or_else(|| "vi".into());
                    let path = entry.path.clone();
                    logging::trace(Group::Viewers, "WRITE external editor", &path)?;
                    self.external(terminal, Command::new(editor).arg(path))?;
                }
            }
            K::F(5) => self.refresh()?,
            K::F(6) => self.input(Action::Move),
            K::F(7) => self.input(Action::Mkdir),
            K::F(9) => {
                if let Some(entry) = self.entries.get(self.cursor) {
                    if self.remote.is_some() {
                        return self.start_remote_job(
                            "Reading file information",
                            Task::Information(entry.clone()),
                        );
                    }
                    let details = files::detail(entry)?;
                    self.view("File information".into(), details);
                }
            }
            K::F(10) => self.open_tree()?,
            K::F(12) => self.modal = Some(Modal::Menu { cursor: 0 }),
            K::Esc => {
                if self.recursive.is_some()
                    && self.visual.is_none()
                    && self.selected.is_empty()
                    && self.search.is_empty()
                {
                    self.restore_find();
                    self.refresh()?;
                    return Ok(());
                }
                if self.visual.take().is_none() {
                    self.selected.clear();
                    self.search.clear();
                    if self.search_results {
                        self.search_results = false;
                        self.refresh()?;
                    }
                    self.status = "Normal mode · marks cleared".into();
                } else {
                    self.status = "Normal mode · marks preserved".into();
                }
            }
            _ => {}
        }
        self.update_visual_selection();
        Ok(())
    }

    fn suspend(&self, terminal: &mut Screen) -> Result<()> {
        logging::trace(Group::App, "SUSPEND terminal job", &self.cwd)?;
        disable_raw_mode()?;
        terminal.show_cursor()?;
        execute!(io::stdout(), LeaveAlternateScreen)?;
        io::stdout().flush()?;
        // Stop the foreground process group; fg resumes execution here.
        let stopped = if unsafe { libc::kill(0, libc::SIGTSTP) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        };
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        terminal.clear()?;
        stopped.context("Could not suspend terminal job")?;
        logging::trace(Group::App, "RESUME terminal job", &self.cwd)?;
        Ok(())
    }

    fn find_first(&mut self) -> bool {
        if self.search.is_empty() {
            return false;
        }
        let pattern = self.search.to_lowercase();
        if let Some(index) = self
            .entries
            .iter()
            .position(|e| !e.parent && e.folded_name.contains(&pattern))
        {
            self.cursor = index;
            self.status = "Search match".into();
            true
        } else {
            self.status = format!("No match: {}", self.search);
            false
        }
    }

    fn find_match(&mut self, direction: SearchDirection) {
        if self.entries.is_empty() || self.search.is_empty() {
            return;
        }
        let pattern = self.search.to_lowercase();
        let count = self.entries.len();
        for delta in 1..=count {
            let index = match direction {
                SearchDirection::Forward => (self.cursor + delta) % count,
                SearchDirection::Backward => (self.cursor + count - delta % count) % count,
            };
            let entry = &self.entries[index];
            if !entry.parent && entry.folded_name.contains(&pattern) {
                self.cursor = index;
                return;
            }
        }
        self.status = format!("No match: {}", self.search);
    }
    fn toggle_all(&mut self) {
        self.visual = None;
        if self.selected.is_empty() {
            self.selected = self
                .entries
                .iter()
                .filter(|e| !e.parent)
                .map(|e| e.path.clone())
                .collect();
        } else {
            self.selected.clear();
        }
    }
    fn invert(&mut self) {
        self.visual = None;
        for entry in self.entries.iter().filter(|e| !e.parent) {
            if !self.selected.remove(&entry.path) {
                self.selected.insert(entry.path.clone());
            }
        }
    }
}

impl DirectoryPicker {
    fn key(&mut self, key: KeyEvent, terminal: &mut Screen) -> Result<PickerCommand> {
        // Search and bookmark dialogs navigate this browser without file actions.
        if matches!(
            self.browser.modal,
            Some(Modal::Search { .. } | Modal::Bookmark(_))
        ) {
            self.browser.key(key, terminal)?;
            return Ok(PickerCommand::Stay);
        }
        if self.browser.busy() {
            if matches!(key.code, K::Esc | K::Char('q')) {
                return Ok(PickerCommand::Cancel);
            }
            return Ok(PickerCommand::Stay);
        }
        match key.code {
            K::Esc | K::Char('q') => return Ok(PickerCommand::Cancel),
            K::F(9) => return Ok(PickerCommand::Choose),
            K::Tab => {
                self.browser.pending_g = false;
                self.focus = match self.focus {
                    PickerFocus::Files => PickerFocus::UseDirectory,
                    PickerFocus::UseDirectory => PickerFocus::Cancel,
                    PickerFocus::Cancel => PickerFocus::Files,
                };
                return Ok(PickerCommand::Stay);
            }
            K::BackTab => {
                self.browser.pending_g = false;
                self.focus = match self.focus {
                    PickerFocus::Files => PickerFocus::Cancel,
                    PickerFocus::UseDirectory => PickerFocus::Files,
                    PickerFocus::Cancel => PickerFocus::UseDirectory,
                };
                return Ok(PickerCommand::Stay);
            }
            K::Enter => {
                match self.focus {
                    PickerFocus::UseDirectory => return Ok(PickerCommand::Choose),
                    PickerFocus::Cancel => return Ok(PickerCommand::Cancel),
                    PickerFocus::Files => {
                        if let Some(entry) = self.browser.entries.get(self.browser.cursor) {
                            if entry.directory {
                                self.browser.navigate(entry.path.clone())?;
                            } else {
                                self.browser.status =
                                    "Files are shown for context; Enter opens folders only".into();
                            }
                        }
                    }
                }
                return Ok(PickerCommand::Stay);
            }
            _ => {}
        }
        let allowed = if key.modifiers.contains(M::CONTROL) && !key.modifiers.contains(M::ALT) {
            matches!(key.code, K::Char('d' | 'u' | 'l' | 'h'))
        } else if key.modifiers.contains(M::ALT) && !key.modifiers.contains(M::CONTROL) {
            matches!(key.code, K::Char('z' | 'Z' | '1' | '2'))
        } else if !key.modifiers.intersects(M::ALT | M::CONTROL) {
            matches!(
                key.code,
                K::Up
                    | K::Down
                    | K::Left
                    | K::Right
                    | K::Home
                    | K::End
                    | K::PageUp
                    | K::PageDown
                    | K::Backspace
                    | K::Char(
                        'h' | 'j'
                            | 'k'
                            | 'l'
                            | 'g'
                            | 'G'
                            | 'H'
                            | 'L'
                            | 'n'
                            | 'N'
                            | '.'
                            | '/'
                            | '~'
                            | '|'
                            | '\\'
                            | 'm'
                            | '\''
                    )
            )
        } else {
            false
        };
        if allowed {
            self.focus = PickerFocus::Files;
            self.browser.key(key, terminal)?;
        } else {
            self.browser.pending_g = false;
            self.browser.status =
                "Navigation only · File actions are disabled · F9 uses this directory".into();
        }
        Ok(PickerCommand::Stay)
    }
}

// Greedy wildcard matching uses constant auxiliary memory, even for long filenames.
fn wildcard(pattern: &str, name: &str) -> bool {
    let pattern: Vec<_> = pattern.to_lowercase().chars().collect();
    let name: Vec<_> = name.to_lowercase().chars().collect();
    let (mut p, mut n, mut star, mut retry) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            p += 1;
            retry = n;
        } else if let Some(s) = star {
            retry += 1;
            n = retry;
            p = s + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

struct TerminalGuard;
impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
    }
}

pub fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut start = None;
    let mut cwd_file = None;
    while let Some(arg) = args.next() {
        // The shell wrapper shares the exact same path and ownership checks.
        if arg == "--print-temp-dir" {
            if start.is_some() || cwd_file.is_some() || args.next().is_some() {
                bail!("--print-temp-dir takes no other arguments");
            }
            let directory = files::temp_dir()?;
            io::stdout().write_all(directory.as_os_str().as_encoded_bytes())?;
            io::stdout().write_all(b"\n")?;
            return Ok(());
        }
        if arg == "--help" || arg == "-h" {
            println!(
                "vimdir [DIRECTORY] [--cwd-file FILE]\n\nModal terminal file manager. q closes remote (with confirmation), or exits locally.\nCtrl+Q / Alt+X exits to the local shell directory. F1 opens help in $PAGER / less.\n/ searches; :fd GLOB finds recursively; : opens commands; ! runs shell commands.\nIn !, fd/find stream output and open results. Ctrl+C keeps partial hits.\nm saves folder bookmarks; ' lists them. M / F6 moves files.\ns connects SFTP with recent-target history and Tab completion.\nSource shell/vimdir.sh to make navigation change your shell directory.\n--cwd-file writes the final directory only after a normal exit.\n--print-temp-dir prints the validated private temporary directory and exits."
            );
            return Ok(());
        }
        if arg == "--cwd-file" {
            cwd_file = Some(PathBuf::from(
                args.next().context("--cwd-file requires a path")?,
            ));
        } else if arg.to_string_lossy().starts_with('-') {
            bail!("Unknown option: {}", arg.to_string_lossy());
        } else if start.replace(PathBuf::from(arg)).is_some() {
            bail!("Only one starting directory is supported");
        }
    }
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        bail!("vimdir requires an interactive terminal");
    }
    let config = Arc::new(Config::load()?);
    logging::init(config.logging)?;
    if let Some(path) = &config.path {
        logging::trace(Group::App, "READ configuration", path)?;
    }
    let cwd = match start {
        Some(path) if path.is_absolute() => path,
        Some(path) => files::current_directory()?.join(path),
        None => files::current_directory()?,
    };
    let mut app = App::new(cwd, config);
    app.refresh()?;
    enable_raw_mode()?;
    let guard = TerminalGuard;
    execute!(io::stdout(), EnterAlternateScreen)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    while !app.quit {
        app.poll_listing()?;
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        let result = if app.ready_preview.is_some() {
            app.open_prepared_preview(&mut terminal)
        } else {
            if !event::poll(Duration::from_millis(50))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            app.key(key, &mut terminal)
        };
        let Err(err) = result else {
            continue;
        };
        app.status = format!("[VIMDIR-1] Operation failed: {err:#}");
        logging::error(app.operation_group(Group::App), &app.status, &app.cwd)?;
        let mut causes = err
            .chain()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n\n");
        // A failed mutation may leave partial work. Show the real directory state.
        if let Err(refresh_err) = app.refresh() {
            app.status.push_str(&format!("; refresh: {refresh_err:#}"));
            causes.push_str(&format!("\n\nDirectory refresh failed: {refresh_err:#}"));
        }
        app.view(
            "Operation failed".into(),
            format!(
                "[VIMDIR-1] Operation failed\n\n{causes}\n\n{}\n\nEsc to return",
                logging::error_notice()
            ),
        );
    }

    drop(guard);
    if let Some(path) = cwd_file {
        logging::trace(Group::App, "WRITE cwd handoff", &path)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .create(true)
            .open(&path)?;
        use std::os::unix::ffi::OsStrExt;
        file.write_all(app.local_cwd().as_os_str().as_bytes())?;
        file.write_all(b"\0")?;
    }
    Ok(())
}
