use crate::{
    files::{self, ENTRY_LIMIT, Entry},
    find::{ISSUE_SAMPLES, MAX_PATH_BYTES, Summary},
    logging::{self, Group},
};
use anyhow::{Result, ensure};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    path::{Component, Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
};

pub struct Results {
    pub command: String,
    pub entries: Vec<Entry>,
    pub summary: Summary,
    pub interrupted: bool,
}

pub struct Capture {
    root: PathBuf,
    delimiter: u8,
    line_buffered_find: bool,
    seen: HashSet<PathBuf>,
    results: Results,
}

impl Capture {
    pub fn new(text: &str, root: &Path) -> Option<Self> {
        let finder = text.split_whitespace().next()?;
        let line_buffered_find = match finder {
            "find" => true,
            "fd" | "fdfind" => false,
            _ => return None,
        };
        let nul = shlex::split(text).is_some_and(|words| {
            let args = words.iter().skip(1);
            if line_buffered_find {
                args.into_iter().any(|word| word == "-print0")
            } else {
                args.take_while(|word| *word != "--")
                    .any(|word| word == "-0" || word == "--null")
            }
        });
        Some(Self {
            root: root.into(),
            delimiter: if nul { 0 } else { b'\n' },
            line_buffered_find,
            seen: HashSet::new(),
            results: Results {
                command: text.into(),
                entries: Vec::new(),
                summary: Summary::default(),
                interrupted: false,
            },
        })
    }

    pub fn shell_text(&self, text: String) -> String {
        if self.line_buffered_find {
            // GNU find buffers stdout when it is a pipe. Flush each result so
            // Ctrl+C preserves paths already printed by the finder.
            format!(
                "stdbuf {} -- {}",
                if self.delimiter == 0 { "-o0" } else { "-oL" },
                text.trim_start()
            )
        } else {
            text
        }
    }

    pub fn run(&mut self, command: &mut Command) -> Result<ExitStatus> {
        let mut child = command.stdout(Stdio::piped()).spawn()?;
        let pipe = child.stdout.take().expect("piped stdout");
        let output = self.relay(pipe);
        if output.is_err() {
            // A terminal or capture failure must not leave the shell unreaped.
            let _ = child.kill();
        }
        let status = child.wait();
        output?;
        Ok(status?)
    }

    fn relay(&mut self, mut pipe: impl Read) -> Result<()> {
        let mut buffer = [0; 8192];
        let mut record = Vec::new();
        let mut too_long = false;
        let mut terminal = io::stdout().lock();
        loop {
            let count = match pipe.read(&mut buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => result?,
            };
            if count == 0 {
                if !record.is_empty()
                    && !self.results.summary.limited
                    && !INTERRUPTED.load(Ordering::Relaxed)
                {
                    self.issue("Finder output ended without a path delimiter".into())?;
                }
                return Ok(());
            }
            let bytes = &buffer[..count];
            terminal.write_all(bytes)?;
            terminal.flush()?;
            if self.results.summary.limited {
                continue;
            }
            for &byte in bytes {
                if byte == self.delimiter {
                    if too_long {
                        self.issue("Finder output path exceeds 4096 bytes".into())?;
                    } else if !record.is_empty() {
                        self.record(&record)?;
                    }
                    record.clear();
                    too_long = false;
                    if self.results.summary.limited {
                        break;
                    }
                } else if record.len() < MAX_PATH_BYTES {
                    record.push(byte);
                } else {
                    too_long = true;
                }
            }
        }
    }

    fn record(&mut self, bytes: &[u8]) -> Result<()> {
        self.results.summary.visited += 1;
        let path = self.root.join(OsStr::from_bytes(bytes));
        let entry = (|| -> Result<Option<Entry>> {
            ensure!(
                path.as_os_str().as_encoded_bytes().len() <= MAX_PATH_BYTES,
                "Finder output path exceeds 4096 bytes"
            );
            let path = resolve_path(&path)?;
            if self.seen.contains(&path) {
                return Ok(None);
            }
            let entry = read_entry(&path)?;
            self.seen.insert(path);
            Ok(Some(entry))
        })();
        match entry {
            Ok(Some(entry)) => {
                self.results.entries.push(entry);
                self.results.summary.hits += 1;
                self.results.summary.limited = self.results.entries.len() == ENTRY_LIMIT;
            }
            Ok(None) => {}
            Err(error) => self.issue(format!("{}: {error:#}", path.display()))?,
        }
        Ok(())
    }

    fn issue(&mut self, message: String) -> Result<()> {
        logging::error(
            Group::Navigation,
            &format!("[VIMDIR-15] {message}"),
            &self.root,
        )?;
        self.results.summary.errors += 1;
        if self.results.summary.issues.len() < ISSUE_SAMPLES {
            self.results.summary.issues.push(message);
        }
        Ok(())
    }

    pub fn finish(mut self, status: ExitStatus) -> Result<Results> {
        self.results.interrupted |=
            status.signal() == Some(libc::SIGINT) || status.code() == Some(130);
        if !status.success() && !self.results.interrupted {
            self.issue(format!("Finder command exited with {status}"))?;
        }
        Ok(self.results)
    }

    pub fn interrupt(&mut self) {
        self.results.interrupted = true;
    }
}

fn resolve_path(path: &Path) -> Result<PathBuf> {
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        // Let the filesystem resolve `..` after symlinks while retaining a
        // final symlink as an actionable file-manager entry.
        let (parent, name) = match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => (parent, Some(name)),
            _ => (path, None),
        };
        logging::trace(Group::Navigation, "READ finder path parent", parent)?;
        let parent = parent.canonicalize()?;
        return Ok(name.map_or_else(|| parent.clone(), |name| parent.join(name)));
    }
    files::logical_path(path)
}

pub fn read_entry(path: &Path) -> Result<Entry> {
    logging::trace(Group::Navigation, "READ shell find result metadata", path)?;
    let metadata = path.symlink_metadata()?;
    Entry::from_find_path(path.into(), &metadata, metadata.modified()?)
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn record_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub struct InterruptGuard(libc::sigaction);

impl InterruptGuard {
    pub fn install() -> io::Result<Self> {
        INTERRUPTED.store(false, Ordering::Relaxed);
        // A caught disposition protects vimdir and resets to the default on
        // exec, so the foreground shell and finder still receive Ctrl+C.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = record_interrupt as *const () as libc::sighandler_t;
        if unsafe { libc::sigemptyset(&mut action.sa_mask) } != 0
            || unsafe { libc::sigaction(libc::SIGINT, &action, &mut previous) } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(previous))
    }

    pub fn interrupted(&self) -> bool {
        INTERRUPTED.load(Ordering::Relaxed)
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        unsafe { libc::sigaction(libc::SIGINT, &self.0, std::ptr::null_mut()) };
    }
}
