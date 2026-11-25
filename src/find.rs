//! Bounded recursive filename discovery; display labels never replace operation paths.
use crate::logging::{self, Group};
use crate::{
    files::{self, ENTRY_LIMIT, Entry, SymlinkTarget},
    remote::Remote,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    time::{Duration, UNIX_EPOCH},
};

const MAX_DEPTH: usize = 512;
const ISSUE_SAMPLES: usize = 32;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Clone)]
enum Token {
    Star,
    Any,
    Literal(char),
    Class {
        excluded: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Clone)]
enum Component {
    Recursive,
    Name(Vec<Token>),
}

#[derive(Clone)]
pub struct Pattern {
    pub text: String,
    components: Vec<Component>,
    basename: bool,
}

pub struct Request {
    pub root: PathBuf,
    pub pattern: Pattern,
    pub hidden: bool,
    pub remote: Option<Arc<Remote>>,
}

#[derive(Default)]
pub struct Summary {
    pub visited: usize,
    pub hits: usize,
    pub errors: usize,
    pub issues: Vec<String>,
    pub limited: bool,
}

pub enum Event {
    Hit(Entry),
    Progress(usize),
    Issue(Option<String>),
    Done(Summary),
}

pub struct Scan {
    cancel: Arc<AtomicBool>,
    pub events: Receiver<Event>,
}

pub struct Reporter {
    group: Group,
    cancel: Arc<AtomicBool>,
    sender: SyncSender<Event>,
    pub summary: Summary,
}

struct Work {
    request: Request,
    reporter: Reporter,
}

impl Pattern {
    pub fn parse(text: &str) -> Result<Self> {
        ensure!(
            !text.is_empty(),
            ":fd requires a glob pattern, for example :fd *.rs"
        );
        ensure!(
            text.len() <= 4096 && !text.contains('\0'),
            "Find pattern is too long or contains NUL"
        );
        let normalized = text.strip_prefix("./").unwrap_or(text);
        ensure!(
            !normalized.starts_with('/'),
            "Find patterns must be relative to the current directory"
        );
        let basename = !normalized.contains('/');
        let mut components = Vec::new();
        for part in normalized.to_lowercase().split('/') {
            ensure!(
                !part.is_empty() && part != "." && part != "..",
                "Invalid find path component"
            );
            if part == "**" && !basename {
                components.push(Component::Recursive);
                continue;
            }
            let mut chars = part.chars().peekable();
            let mut tokens = Vec::new();
            while let Some(ch) = chars.next() {
                tokens.push(match ch {
                    '*' => Token::Star,
                    '?' => Token::Any,
                    '\\' => {
                        Token::Literal(chars.next().context("Trailing escape in find pattern")?)
                    }
                    '[' => {
                        let excluded = matches!(chars.peek(), Some('!' | '^'));
                        if excluded {
                            chars.next();
                        }
                        let mut members = Vec::new();
                        let mut closed = false;
                        while let Some(ch) = chars.next() {
                            if ch == ']' && !members.is_empty() {
                                closed = true;
                                break;
                            }
                            members.push(if ch == '\\' {
                                (chars.next().context("Trailing class escape")?, true)
                            } else {
                                (ch, false)
                            });
                        }
                        ensure!(closed, "Unclosed or empty character class in find pattern");
                        let mut ranges = Vec::new();
                        let mut i = 0;
                        while i < members.len() {
                            if i + 2 < members.len() && members[i + 1] == ('-', false) {
                                ensure!(
                                    members[i].0 <= members[i + 2].0,
                                    "Reversed character range in find pattern"
                                );
                                ranges.push((members[i].0, members[i + 2].0));
                                i += 3;
                            } else {
                                ranges.push((members[i].0, members[i].0));
                                i += 1;
                            }
                        }
                        Token::Class { excluded, ranges }
                    }
                    _ => Token::Literal(ch),
                });
            }
            components.push(Component::Name(tokens));
        }
        Ok(Self {
            text: text.into(),
            components,
            basename,
        })
    }

    pub fn matches(&self, relative: &Path) -> bool {
        if self.basename {
            let Some(name) = relative.file_name() else {
                return false;
            };
            let Component::Name(tokens) = &self.components[0] else {
                unreachable!()
            };
            return name_matches(tokens, &name.to_string_lossy().to_lowercase());
        }
        let parts: Vec<_> = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        let mut before = vec![false; parts.len() + 1];
        before[0] = true;
        for component in &self.components {
            let mut after = vec![false; parts.len() + 1];
            match component {
                Component::Recursive => {
                    after[0] = before[0];
                    for i in 1..after.len() {
                        after[i] = before[i] || after[i - 1];
                    }
                }
                Component::Name(tokens) => {
                    for i in 1..after.len() {
                        after[i] = before[i - 1] && name_matches(tokens, &parts[i - 1]);
                    }
                }
            }
            before = after;
        }
        before[parts.len()]
    }
}

fn name_matches(tokens: &[Token], text: &str) -> bool {
    let chars: Vec<_> = text.chars().collect();
    let mut before = vec![false; chars.len() + 1];
    before[0] = true;
    for token in tokens {
        let mut after = vec![false; chars.len() + 1];
        if matches!(token, Token::Star) {
            after[0] = before[0];
            for i in 1..after.len() {
                after[i] = before[i] || after[i - 1];
            }
        } else {
            for i in 1..after.len() {
                let ch = chars[i - 1];
                after[i] = before[i - 1]
                    && match token {
                        Token::Any => true,
                        Token::Literal(expected) => ch == *expected,
                        Token::Class { excluded, ranges } => {
                            ranges.iter().any(|(start, end)| *start <= ch && ch <= *end)
                                != *excluded
                        }
                        Token::Star => unreachable!(),
                    };
            }
        }
        before = after;
    }
    before[chars.len()]
}

fn worker() -> &'static SyncSender<Work> {
    static WORKER: OnceLock<SyncSender<Work>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = mpsc::sync_channel::<Work>(2);
        std::thread::Builder::new()
            .name("recursive-find".into())
            .spawn(move || {
                for mut work in receiver {
                    if work.reporter.stopped() {
                        continue;
                    }
                    let result = if let Some(remote) = &work.request.remote {
                        remote.find(&work.request, &mut work.reporter)
                    } else {
                        visit_local(&work.request, &work.request.root, 0, &mut work.reporter)
                    };
                    if let Err(error) = result {
                        // Logging failure is itself a scan failure, visible to the user.
                        work.reporter.summary.errors += 1;
                        work.reporter
                            .summary
                            .issues
                            .push(format!("{}: {error:#}", work.request.root.display()));
                    }
                    let summary = std::mem::take(&mut work.reporter.summary);
                    work.reporter.emit(Event::Done(summary));
                }
            })
            .expect("start recursive find worker");
        sender
    })
}

impl Scan {
    pub fn start(request: Request) -> Result<Self> {
        ensure!(
            request.root.as_os_str().as_encoded_bytes().len() <= MAX_PATH_BYTES,
            "Find root exceeds path limit (4096 bytes)"
        );
        let (sender, events) = mpsc::sync_channel(128);
        let cancel = Arc::new(AtomicBool::new(false));
        let reporter = Reporter {
            group: if request.remote.is_some() {
                Group::Ssh
            } else {
                Group::Navigation
            },
            cancel: cancel.clone(),
            sender,
            summary: Summary::default(),
        };
        match worker().try_send(Work { request, reporter }) {
            Ok(()) => Ok(Self { cancel, events }),
            Err(TrySendError::Full(_)) => {
                bail!("Find worker is busy finishing canceled scans; retry shortly")
            }
            Err(TrySendError::Disconnected(_)) => {
                bail!("Recursive find worker stopped unexpectedly")
            }
        }
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Reporter {
    pub fn accepts_path(&mut self, path: &Path) -> Result<bool> {
        if path.as_os_str().as_encoded_bytes().len() <= MAX_PATH_BYTES {
            return Ok(true);
        }
        self.issue(path, &"Find path exceeds length limit (4096 bytes)")?;
        Ok(false)
    }

    pub fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed) || self.summary.limited
    }

    fn emit(&self, mut event: Event) -> bool {
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return false;
            }
            match self.sender.try_send(event) {
                Ok(()) => return true,
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(pending)) => {
                    event = pending;
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }

    pub fn issue(&mut self, path: &Path, error: &dyn std::fmt::Display) -> Result<()> {
        logging::error(
            self.group,
            &format!("[VIMDIR-15] Recursive find: {error}"),
            path,
        )?;
        self.summary.errors += 1;
        let mut sample = None;
        if self.summary.issues.len() < ISSUE_SAMPLES {
            let message = format!("{}: {error}", path.display());
            self.summary.issues.push(message.clone());
            sample = Some(message);
        }
        self.emit(Event::Issue(sample));
        Ok(())
    }

    pub fn visited(&mut self) {
        self.summary.visited += 1;
        if self.summary.visited.is_multiple_of(128) {
            self.emit(Event::Progress(self.summary.visited));
        }
    }

    pub fn hit(&mut self, entry: Entry) {
        if self.emit(Event::Hit(entry)) {
            self.summary.hits += 1;
            self.summary.limited = self.summary.hits >= ENTRY_LIMIT;
        }
    }
}

fn visit_local(
    request: &Request,
    directory: &Path,
    depth: usize,
    reporter: &mut Reporter,
) -> Result<()> {
    if reporter.stopped() {
        return Ok(());
    }
    if depth >= MAX_DEPTH {
        return reporter.issue(
            directory,
            &"Directory nesting exceeds find depth limit (512)",
        );
    }
    logging::trace(
        Group::Navigation,
        "READ recursive find directory",
        directory,
    )?;
    let items = match std::fs::read_dir(directory) {
        Ok(items) => items,
        Err(error) => return reporter.issue(directory, &error),
    };
    for item in items {
        if reporter.stopped() {
            break;
        }
        let item = match item {
            Ok(item) => item,
            Err(error) => {
                reporter.issue(directory, &error)?;
                continue;
            }
        };
        let name = item.file_name().to_string_lossy().into_owned();
        if !request.hidden && name.starts_with('.') {
            continue;
        }
        let path = item.path();
        if !reporter.accepts_path(&path)? {
            continue;
        }
        reporter.visited();
        let metadata = match item.path().symlink_metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                reporter.issue(&path, &error)?;
                continue;
            }
        };
        let is_directory = metadata.is_dir();
        if request.pattern.matches(path.strip_prefix(&request.root)?) {
            use std::os::unix::fs::PermissionsExt;
            let modified = match metadata.modified() {
                Ok(modified) => modified,
                Err(error) => {
                    reporter.issue(&path, &error)?;
                    UNIX_EPOCH
                }
            };
            let link = metadata.is_symlink();
            let dangling_link =
                link && matches!(files::symlink_target(&path)?, SymlinkTarget::Dangling);
            reporter.hit(Entry {
                path: path.clone(),
                folded_name: name.to_lowercase(),
                name,
                directory: is_directory,
                link,
                dangling_link,
                executable: metadata.permissions().mode() & 0o111 != 0,
                size_bytes: metadata.len(),
                modified,
                parent: false,
            });
        }
        if is_directory {
            visit_local(request, &path, depth + 1, reporter)?;
        }
    }
    Ok(())
}

/// Reject overlapping sources and ambiguous flattened destination names before mutations.
pub fn validate_sources(paths: &[PathBuf], entries: &[Entry]) -> Result<()> {
    let selected: std::collections::HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let directories: std::collections::HashSet<&Path> = entries
        .iter()
        .filter(|entry| entry.directory && !entry.link && selected.contains(entry.path.as_path()))
        .map(|entry| entry.path.as_path())
        .collect();
    for path in paths {
        for parent in path.ancestors().skip(1) {
            ensure!(
                !directories.contains(parent),
                "Selection overlaps: {} contains {}; unmark one",
                parent.display(),
                path.display()
            );
        }
    }
    Ok(())
}

pub fn validate_names(paths: &[PathBuf]) -> Result<()> {
    let mut names = std::collections::HashSet::new();
    for path in paths {
        let name = path.file_name().context("Missing source filename")?;
        ensure!(
            names.insert(name),
            "Duplicate destination filename: {}; select or rename one source",
            name.to_string_lossy()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        time::{Instant, SystemTime},
    };

    fn request(root: &Path, pattern: &str) -> Request {
        Request {
            root: root.into(),
            pattern: Pattern::parse(pattern).unwrap(),
            hidden: false,
            remote: None,
        }
    }

    fn collect(request: Request) -> Result<(Vec<Entry>, Summary)> {
        let scan = Scan::start(request)?;
        let mut hits = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let event = scan
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))?;
            match event {
                Event::Hit(entry) => hits.push(entry),
                Event::Done(summary) => return Ok((hits, summary)),
                Event::Progress(_) | Event::Issue(_) => {}
            }
        }
    }

    #[test]
    fn glob_patterns_match_basenames_and_relative_paths_without_shell_expansion() -> Result<()> {
        for (pattern, yes, no) in [
            ("*.rs", "src/MAIN.RS", "src/main.rs.bak"),
            ("src/**/*.rs", "SRC/deep/main.rs", "tests/main.rs"),
            ("src/**/*.rs", "src/main.rs", "src/main.rs/nested.txt"),
            ("src/*.rs", "src/main.rs", "src/deep/main.rs"),
            ("[a-c]?.txt", "nested/B1.TXT", "nested/d1.txt"),
            ("[!a-c]*", "nested/zebra", "nested/bear"),
            ("[a\\-z].txt", "nested/-.txt", "nested/b.txt"),
            (
                "literal\\*.txt",
                "nested/literal*.txt",
                "nested/literal-other.txt",
            ),
            ("中?.txt", "folder/中A.TXT", "folder/中文长.txt"),
            ("a b.txt", "folder/a b.txt", "folder/ab.txt"),
        ] {
            let glob = Pattern::parse(pattern)?;
            assert!(glob.matches(Path::new(yes)), "{pattern} should match {yes}");
            assert!(
                !glob.matches(Path::new(no)),
                "{pattern} should not match {no}"
            );
        }
        for invalid in [
            "",
            "[abc",
            "[z-a]",
            "trailing\\",
            "/absolute/*",
            "../*",
            "a//b",
        ] {
            assert!(Pattern::parse(invalid).is_err(), "Accepted {invalid:?}");
        }
        Ok(())
    }

    #[test]
    fn recursive_scan_reports_real_hits_without_following_links_and_exposes_incomplete_results()
    -> Result<()> {
        let root = files::temp_dir()?.join(format!(
            "vd-find-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        eprintln!("Writing recursive find fixtures {}", root.display());
        fs::create_dir_all(root.join("src/deep"))?;
        fs::create_dir(root.join(".hidden"))?;
        for name in [
            "root.RS",
            "src/main.rs",
            "src/deep/main.rs",
            ".hidden/secret.rs",
            "negative.txt",
        ] {
            fs::write(root.join(name), name.as_bytes())?;
        }
        symlink(&root, root.join("src/loop"))?;
        symlink(root.join("absent"), root.join("broken.rs"))?;
        let result = (|| -> Result<()> {
            let (hits, summary) = collect(request(&root, "*.rs"))?;
            assert_eq!(summary.errors, 0);
            assert!(!summary.limited);
            let mut paths: Vec<_> = hits
                .iter()
                .map(|hit| hit.path.strip_prefix(&root).unwrap().to_path_buf())
                .collect();
            paths.sort();
            assert_eq!(
                paths,
                ["broken.rs", "root.RS", "src/deep/main.rs", "src/main.rs"].map(PathBuf::from)
            );
            assert!(
                hits.iter()
                    .any(|hit| hit.name == "broken.rs" && hit.link && !hit.directory)
            );
            let mut all = request(&root, "*.rs");
            all.hidden = true;
            assert_eq!(collect(all)?.0.len(), 5);
            let (paths, summary) = collect(request(&root.join("missing"), "*"))?;
            assert!(paths.is_empty());
            assert_eq!(summary.errors, 1);
            assert!(summary.issues[0].contains("missing"));
            fs::create_dir(root.join("denied"))?;
            fs::set_permissions(root.join("denied"), fs::Permissions::from_mode(0o0))?;
            let (_, denied) = collect(request(&root, "*.rs"))?;
            assert!(
                denied.errors > 0 && denied.issues.iter().any(|issue| issue.contains("denied"))
            );
            fs::set_permissions(root.join("denied"), fs::Permissions::from_mode(0o700))?;
            let (all, _) = collect(request(&root, "*"))?;
            assert!(validate_sources(&[root.join("src"), root.join("src/main.rs")], &all).is_err());
            assert!(
                validate_names(&[root.join("src/main.rs"), root.join("src/deep/main.rs")]).is_err()
            );
            assert!(validate_sources(&[root.join("src/loop"), root.join("root.RS")], &all).is_ok());
            eprintln!(
                "Reading recursive find negative control {}",
                root.join("negative.txt").display()
            );
            assert_eq!(fs::read(root.join("negative.txt"))?, b"negative.txt");
            Ok(())
        })();
        if root.join("denied").exists() {
            fs::set_permissions(root.join("denied"), fs::Permissions::from_mode(0o700))?;
        }
        eprintln!("Removing recursive find fixtures {}", root.display());
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn recursive_scan_caps_results_and_cancellation_releases_backpressure() -> Result<()> {
        let root = files::temp_dir()?.join(format!(
            "vd-find-limit-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        eprintln!("Writing recursive find limit fixtures {}", root.display());
        fs::create_dir_all(root.join("empty"))?;
        for index in 0..=ENTRY_LIMIT {
            fs::write(root.join(format!("hit-{index}.txt")), b"hit")?;
        }
        let result = (|| -> Result<()> {
            let (hits, summary) = collect(request(&root, "*.txt"))?;
            assert_eq!(hits.len(), ENTRY_LIMIT);
            assert!(summary.limited);
            let scan = Scan::start(request(&root, "*.txt"))?;
            assert!(matches!(
                scan.events.recv_timeout(Duration::from_secs(5))?,
                Event::Hit(_)
            ));
            drop(scan);
            let (hits, summary) = collect(request(&root.join("empty"), "*"))?;
            assert!(
                hits.is_empty() && summary.errors == 0 && !summary.limited,
                "Canceled scan leaked hits into replacement scan"
            );
            Ok(())
        })();
        eprintln!("Removing recursive find limit fixtures {}", root.display());
        fs::remove_dir_all(root)?;
        result
    }
}
