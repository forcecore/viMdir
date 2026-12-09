//! OpenSSH owns authentication and bulk copies; this module coordinates remote jobs.
use crate::bookmarks::Scope as BookmarkScope;
use crate::files::{self, ENTRY_LIMIT, Entry, Listing, Sort, SymlinkTarget};
use crate::logging::{self, Group};
use crate::preview::{self, Prepared};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, future::BoxFuture};
use openssh_sftp_client::{Sftp, SftpOptions};
use std::{
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    runtime::Runtime,
    sync::oneshot,
};

pub struct Remote {
    pub host: String,
    pub bookmark_scope: BookmarkScope,
    pub home: PathBuf,
    control: PathBuf,
    child: Child,
    sftp: Sftp,
    runtime: Runtime,
}

pub struct Transfer {
    pub paths: Vec<PathBuf>,
    pub destination: PathBuf,
    pub direction: Direction,
    pub confirm: bool,
}

#[derive(Clone, Copy)]
pub enum OverwriteChoice {
    Yes,
    No,
    All,
    None,
}

impl OverwriteChoice {
    pub const OPTIONS: [(Self, &str); 4] = [
        (Self::Yes, "Yes"),
        (Self::No, "No"),
        (Self::All, "All"),
        (Self::None, "None"),
    ];
}

pub struct Overwrite {
    pub target: PathBuf,
    pub cursor: usize,
    pub reply: oneshot::Sender<OverwriteChoice>,
}

struct StagedCopy {
    directory: PathBuf,
    direction: Direction,
    scp: Option<Child>,
}

enum CopyPlacement {
    New,
    Replace,
}

enum Endpoint {
    Local,
    Remote,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Direction {
    Upload,
    Download,
}

pub enum SyncRun {
    Preview,
    Apply,
}

pub struct SyncDialog {
    pub local: PathBuf,
    pub remote: PathBuf,
    pub direction: Direction,
    pub archive: bool,
    pub update: bool,
    pub compress: bool,
    pub delete: bool,
    pub cursor: usize,
}

pub enum Task {
    Information(Entry),
    Preview(PathBuf),
    Copy(Transfer),
    Rename(Vec<(PathBuf, PathBuf)>),
    Move {
        paths: Vec<PathBuf>,
        destination: PathBuf,
    },
    Mkdir(PathBuf),
    Delete(Vec<PathBuf>),
}

pub enum Progress {
    Item(PathBuf),
    Overwrite(Overwrite),
    Done(Result<Outcome>),
}

pub enum Outcome {
    Information(String),
    Changed,
    Preview(Prepared),
    Archive(Result<crate::archive::Completion>),
}

pub struct Job {
    pub bytes: Arc<AtomicU64>,
    pub cancel: Arc<AtomicBool>,
    pub events: Receiver<Progress>,
    pub description: String,
}

impl Job {
    pub(crate) fn start(
        description: String,
        operation: impl FnOnce(&Reporter) -> Result<Outcome> + Send + 'static,
    ) -> Result<Self> {
        let (tx, events) = mpsc::sync_channel(16);
        let cancel = Arc::new(AtomicBool::new(false));
        let bytes = Arc::new(AtomicU64::new(0));
        let reporter = Reporter {
            sender: tx.clone(),
            bytes: bytes.clone(),
            cancel: cancel.clone(),
        };
        std::thread::Builder::new()
            .name("vimdir-operation".into())
            .spawn(move || {
                let result = operation(&reporter);
                let _ = tx.send(Progress::Done(result)); // The browser may already be closed.
            })?;
        Ok(Self {
            bytes,
            cancel,
            events,
            description,
        })
    }
}

pub(crate) struct Reporter {
    sender: SyncSender<Progress>,
    bytes: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
}

impl Reporter {
    pub(crate) fn item(&self, path: PathBuf) -> Result<()> {
        self.check_cancelled()?;
        let _ = self.sender.try_send(Progress::Item(path)); // Progress may coalesce; completion is delivered reliably.
        Ok(())
    }

    pub(crate) fn check_cancelled(&self) -> Result<()> {
        ensure!(
            !self.cancel.load(Ordering::Relaxed),
            "Operation cancelled; partial work may remain"
        );
        Ok(())
    }

    async fn overwrite(&self, target: &Path) -> Result<OverwriteChoice> {
        let (reply, decision) = oneshot::channel();
        self.sender.send(Progress::Overwrite(Overwrite {
            target: target.into(),
            cursor: 1,
            reply,
        }))?;
        decision.await.context("Overwrite prompt cancelled")
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.child.start_kill(); // Reap the owned SSH child when the Tokio runtime shuts down.
        if let Some(dir) = self.control.parent() {
            let _ = logging::trace(Group::Ssh, "REMOVE private SSH control folder", dir);
            if let Err(error) = fs::remove_dir_all(dir) {
                let _ = logging::error(
                    Group::Ssh,
                    &format!("[VIMDIR-9] SSH control cleanup failed: {error}"),
                    dir,
                );
            }
        }
    }
}

impl Remote {
    pub fn find(
        &self,
        request: &crate::find::Request,
        reporter: &mut crate::find::Reporter,
    ) -> Result<()> {
        self.runtime
            .block_on(self.find_directory(request, &request.root, 0, reporter))
    }

    fn find_directory<'a>(
        &'a self,
        request: &'a crate::find::Request,
        path: &'a Path,
        depth: usize,
        reporter: &'a mut crate::find::Reporter,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if reporter.stopped() {
                return Ok(());
            }
            if depth >= 512 {
                return reporter.issue(path, &"Directory nesting exceeds find depth limit (512)");
            }
            self.trace("READ recursive find directory", path)?;
            let handle =
                match tokio::time::timeout(Duration::from_secs(30), self.sftp.fs().open_dir(path))
                    .await
                {
                    Ok(Ok(handle)) => handle,
                    Ok(Err(error)) => return reporter.issue(path, &error),
                    Err(error) => return reporter.issue(path, &error),
                };
            let mut directory = Box::pin(handle.read_dir());
            while !reporter.stopped() {
                let item =
                    match tokio::time::timeout(Duration::from_secs(30), directory.next()).await {
                        Ok(Some(Ok(item))) => item,
                        Ok(None) => break,
                        Ok(Some(Err(error))) => return reporter.issue(path, &error),
                        Err(error) => return reporter.issue(path, &error),
                    };
                let filename = item.filename();
                let name = filename.to_string_lossy().into_owned();
                if name == "." || name == ".." {
                    continue;
                }
                ensure!(
                    filename.components().count() == 1 && !filename.is_absolute(),
                    "Invalid SFTP find entry"
                );
                if !request.hidden && name.starts_with('.') {
                    continue;
                }
                let child = path.join(filename);
                if !reporter.accepts_path(&child)? {
                    continue;
                }
                reporter.visited();
                let metadata = item.metadata();
                let Some(kind) = metadata.file_type() else {
                    reporter.issue(&child, &"SFTP server omitted file type")?;
                    continue;
                };
                let link = kind.is_symlink();
                let is_directory = kind.is_dir() && !link;
                if request.pattern.matches(child.strip_prefix(&request.root)?) {
                    let dangling_link = if link {
                        match self.symlink_target(&child).await {
                            Ok(target) => matches!(target, SymlinkTarget::Dangling),
                            Err(error) => {
                                // Keep the find hit when optional color metadata is unavailable.
                                self.trace(
                                    &format!("READ SFTP symlink target failed: {error:#}"),
                                    &child,
                                )?;
                                false
                            }
                        }
                    } else {
                        false
                    };
                    reporter.hit(Entry {
                        path: child.clone(),
                        name: name.clone(),
                        folded_name: name.to_lowercase(),
                        directory: is_directory,
                        link,
                        dangling_link,
                        executable: metadata.permissions().is_some_and(|p| {
                            p.execute_by_owner() || p.execute_by_group() || p.execute_by_other()
                        }),
                        size_bytes: metadata.len().unwrap_or(0),
                        modified: metadata
                            .modified()
                            .map(|time| time.as_system_time())
                            .unwrap_or(UNIX_EPOCH),
                        parent: false,
                    });
                }
                if is_directory {
                    self.find_directory(request, &child, depth + 1, reporter)
                        .await?;
                }
            }
            Ok(())
        })
    }

    pub fn connect(host: &str) -> Result<Arc<Self>> {
        ensure!(
            !host.is_empty()
                && !host.starts_with('-')
                && !host.chars().any(char::is_whitespace)
                && !host.contains('/')
                && !host.contains('\0'),
            "Enter an SSH host alias or user@host"
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?;
        let dir = files::temp_dir()?.join(format!(
            "ssh-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::Ssh, "WRITE private SSH control folder", &dir)?;
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let control = dir.join("s");
        let result = runtime.block_on(async {
            let mut child = tokio::process::Command::new("ssh")
                .args([
                    "-T",
                    "-o",
                    "ControlMaster=auto",
                    "-o",
                    "ControlPersist=no",
                    "-o",
                    "ServerAliveInterval=10",
                    "-o",
                    "ServerAliveCountMax=3",
                    "-S",
                ])
                .arg(&control)
                .args(["-s", "--", host, "sftp"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .context("Could not start ssh; install OpenSSH")?;
            let sftp = tokio::time::timeout(
                Duration::from_secs(120),
                Sftp::new(
                    child.stdin.take().unwrap(),
                    child.stdout.take().unwrap(),
                    SftpOptions::default(),
                ),
            )
            .await
            .context("SSH connection/authentication timed out")??;
            let home = sftp.fs().canonicalize(".").await?;
            // OpenSSH resolves aliases and user overrides; never read ~/.ssh directly
            // or log the configuration output (which can contain credential paths).
            let config = tokio::time::timeout(
                Duration::from_secs(30),
                tokio::process::Command::new("ssh")
                    .args(["-G", "-T", "-s", "--", host, "sftp"])
                    .stdin(Stdio::null())
                    .stderr(Stdio::inherit())
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .context("OpenSSH identity resolution timed out")??;
            ensure!(
                config.status.success(),
                "OpenSSH could not resolve the bookmark user/host"
            );
            let bookmark_scope = BookmarkScope::from_ssh_config(
                std::str::from_utf8(&config.stdout)
                    .context("OpenSSH configuration is not UTF-8")?,
            )?;
            Ok::<_, anyhow::Error>((child, sftp, home, bookmark_scope))
        });
        let (child, sftp, home, bookmark_scope) = match result {
            Ok(connected) => connected,
            Err(error) => {
                logging::trace(Group::Ssh, "REMOVE failed SSH control folder", &dir)?;
                fs::remove_dir_all(&dir)?;
                return Err(error)
                    .context("[VIMDIR-9] SFTP connection failed; check OpenSSH's messages");
            }
        };
        logging::trace(Group::Ssh, &format!("CONNECTED SFTP {host}"), &home)?;
        Ok(Arc::new(Self {
            host: host.into(),
            bookmark_scope,
            home,
            control,
            child,
            sftp,
            runtime,
        }))
    }

    pub fn check_directory(&self, path: &Path) -> Result<()> {
        self.trace("READ SFTP initial directory access", path)?;
        self.runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(30), async {
                    self.sftp.fs().open_dir(path).await?.close().await
                })
                .await
                .context("Initial remote directory check timed out")??;
                Ok::<_, anyhow::Error>(())
            })
            .with_context(|| format!("Cannot open remote directory {}", path.display()))
    }

    pub fn list(
        &self,
        path: &Path,
        hidden: bool,
        sort: Sort,
        reverse: bool,
        query: &str,
        cancelled: impl Fn() -> bool,
    ) -> Result<Listing> {
        self.runtime.block_on(async {
            let path = files::logical_path(path)?;
            logging::trace(
                Group::Ssh,
                &format!("READ SFTP directory {}", self.host),
                &path,
            )?;
            let mut directory = Box::pin(self.sftp.fs().open_dir(&path).await?.read_dir());
            let mut entries = Vec::new();
            let pattern = query.to_lowercase();
            let mut limited = false;
            loop {
                ensure!(!cancelled(), "Remote directory read cancelled");
                let next = tokio::time::timeout(Duration::from_secs(30), directory.next())
                    .await
                    .context("Remote directory read timed out")?;
                let Some(item) = next else {
                    break;
                };
                let item = item?;
                let filename = item.filename();
                ensure!(
                    filename.components().count() == 1 && !filename.is_absolute(),
                    "Invalid SFTP directory entry"
                );
                let name = filename.to_string_lossy().into_owned();
                if name == "."
                    || name == ".."
                    || (!hidden && name.starts_with('.'))
                    || !name.to_lowercase().contains(&pattern)
                {
                    continue;
                }
                let meta = item.metadata();
                let kind = meta.file_type().context("SFTP server omitted file type")?;
                let entry_path = path.join(filename);
                let link = kind.is_symlink();
                let target = if link {
                    Some(self.symlink_target(&entry_path).await?)
                } else {
                    None
                };
                entries.push(Entry {
                    path: entry_path,
                    folded_name: name.to_lowercase(),
                    name,
                    directory: kind.is_dir() || matches!(target, Some(SymlinkTarget::Directory)),
                    link,
                    dangling_link: matches!(target, Some(SymlinkTarget::Dangling)),
                    executable: meta.permissions().is_some_and(|p| {
                        p.execute_by_owner() || p.execute_by_group() || p.execute_by_other()
                    }),
                    size_bytes: meta.len().unwrap_or(0),
                    modified: meta
                        .modified()
                        .map(|t| t.as_system_time())
                        .unwrap_or(UNIX_EPOCH),
                    parent: false,
                });
                if entries.len() == ENTRY_LIMIT {
                    limited = true;
                    break;
                }
            }
            files::sort_listing_entries(&mut entries, sort, reverse);
            if let Some(parent) = path.parent() {
                entries.insert(
                    0,
                    Entry {
                        path: parent.into(),
                        name: "..".into(),
                        folded_name: "..".into(),
                        directory: true,
                        link: false,
                        dangling_link: false,
                        executable: false,
                        size_bytes: 0,
                        modified: UNIX_EPOCH,
                        parent: true,
                    },
                );
            }
            Ok(Listing {
                path,
                entries,
                limited,
            })
        })
    }

    async fn symlink_target(&self, path: &Path) -> Result<SymlinkTarget> {
        self.trace("READ SFTP symlink target", path)?;
        match tokio::time::timeout(Duration::from_secs(30), self.sftp.fs().metadata(path))
            .await
            .context("Remote symlink target read timed out")?
        {
            Ok(target) if target.file_type().is_some_and(|kind| kind.is_dir()) => {
                Ok(SymlinkTarget::Directory)
            }
            Ok(_) => Ok(SymlinkTarget::Other),
            Err(openssh_sftp_client::Error::SftpError(
                openssh_sftp_client::error::SftpErrorKind::NoSuchFile,
                _,
            )) => Ok(SymlinkTarget::Dangling),
            Err(error) => Err(error.into()),
        }
    }

    pub fn job(self: &Arc<Self>, description: String, task: Task) -> Result<Job> {
        let remote = self.clone();
        Job::start(description, move |reporter| remote.run_task(task, reporter))
    }

    pub(crate) fn archive_fs(&self) -> openssh_sftp_client::fs::Fs {
        self.sftp.fs()
    }

    pub(crate) fn archive_command(&self, script: &OsStr) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("ssh");
        command
            .args(["-T", "-o", "BatchMode=yes", "-S"])
            .arg(&self.control)
            .args(["--", &self.host])
            .arg(script);
        command
    }

    fn run_task(&self, task: Task, reporter: &Reporter) -> Result<Outcome> {
        let remote = self;
        let signal = &reporter.cancel;
        remote.runtime.block_on(async {
                let mut staging = None;
                let result = async {
                    let operation = async {
                        match task {
                            Task::Information(entry) => {
                                reporter.item(entry.path.clone())?;
                                return remote.information(&entry).await.map(Outcome::Information);
                            }
                            Task::Preview(path) => {
                                reporter.item(path.clone())?;
                                return remote.preview(&path, &reporter.bytes).await.map(Outcome::Preview);
                            }
                            Task::Copy(transfer) => {
                                remote.copy_transfer(transfer, reporter, &mut staging).await?;
                            }
                            Task::Mkdir(path) => { remote.trace("WRITE SFTP mkdir", &path)?; remote.sftp.fs().create_dir(path).await?; }
                            Task::Rename(plan) => {
                                for (source, target) in plan {
                                    remote.trace("RENAME SFTP source", &source)?;
                                    remote.trace("WRITE SFTP rename destination", &target)?;
                                    remote.rename_no_replace(&source, &target).await?;
                                }
                            }
                            Task::Move { paths, destination } => {
                                let destination = files::logical_path(&destination)?;
                                let into_dir = match remote.sftp.fs().metadata(&destination).await {
                                    Ok(meta) => meta.file_type().is_some_and(|kind| kind.is_dir()),
                                    Err(openssh_sftp_client::Error::SftpError(openssh_sftp_client::error::SftpErrorKind::NoSuchFile, _)) => false,
                                    Err(error) => return Err(error.into()),
                                };
                                ensure!(paths.len() == 1 || into_dir, "Multiple entries need an existing destination directory");
                                crate::find::validate_names(&paths)?;
                                for source in &paths {
                                    let target = if into_dir { destination.join(source.file_name().context("Missing source name")?) } else { destination.clone() };
                                    ensure!(!target.starts_with(source), "Move destination is inside source: {}", source.display());
                                    remote.require_absent(&target).await?;
                                }
                                for source in paths {
                                    let target = if into_dir { destination.join(source.file_name().context("Missing source name")?) } else { destination.clone() };
                                    remote.trace("MOVE SFTP source", &source)?;
                                    remote.trace("WRITE SFTP move destination", &target)?;
                                    remote.rename_no_replace(&source, &target).await?;
                                }
                            }
                            Task::Delete(paths) => {
                                for path in paths { remote.remove_one(&path, reporter, 0).await?; }
                            }
                        }
                        Ok::<_, anyhow::Error>(Outcome::Changed)
                    };
                    tokio::pin!(operation);
                    loop {
                        ensure!(!signal.load(Ordering::Relaxed), "Operation cancelled; partial work may remain");
                        tokio::select! {
                            result = &mut operation => return result,
                            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                                ensure!(!signal.load(Ordering::Relaxed), "Operation cancelled; partial destination work may remain");
                            }
                        }
                    }
                }.await;
                if let Some(mut staged) = staging {
                    let cleanup = tokio::time::timeout(Duration::from_secs(5), async {
                        if let Some(child) = &mut staged.scp
                            && let Some(pid) = child.id()
                        {
                            // The transfer owns this process group, including scp's ssh child.
                            if unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) } != 0 {
                                let error = std::io::Error::last_os_error();
                                if error.raw_os_error() != Some(libc::ESRCH) {
                                    return Err(error).context("Stop scp process group");
                                }
                            }
                            child.wait().await.context("Reap scp")?;
                        }
                        remote.remove_staging(&staged).await
                    }).await;
                    if let Err(error) = cleanup.context("Copy staging cleanup timed out").and_then(|result| result) {
                        logging::error(Group::Ssh, &format!("[VIMDIR-10] Copy staging cleanup failed: {error:#}"), &staged.directory)?;
                    }
                }
                result
        })
    }

    fn trace(&self, action: &str, path: &Path) -> Result<()> {
        logging::trace(Group::Ssh, &format!("{action} {}", self.host), path)
    }

    pub(crate) async fn require_absent(&self, path: &Path) -> Result<()> {
        self.trace("READ destination preflight", path)?;
        match self.sftp.fs().symlink_metadata(path).await {
            Ok(_) => anyhow::bail!("Destination already exists: {}", path.display()),
            Err(openssh_sftp_client::Error::SftpError(
                openssh_sftp_client::error::SftpErrorKind::NoSuchFile,
                _,
            )) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn information(&self, entry: &Entry) -> Result<String> {
        self.trace("READ remote file identification", &entry.path)?;
        let details = format!(
            "{}:{}\n\nSize: {} bytes\nDirectory: {}\nSymlink: {}",
            self.host,
            entry.path.display(),
            entry.size_bytes,
            entry.directory,
            entry.link
        );
        let mut remote_command =
            b"command -v file >/dev/null 2>&1 || exit 127; exec file --brief -- ".to_vec();
        remote_command
            .extend_from_slice(&shlex::bytes::try_quote(entry.path.as_os_str().as_bytes())?);
        let mut command = tokio::process::Command::new("ssh");
        command
            .args(["-T", "-o", "BatchMode=yes", "-S"])
            .arg(&self.control)
            .args(["--", &self.host])
            .arg(std::ffi::OsString::from_vec(remote_command));
        let detection = crate::file_info::capture(&mut command)
            .await
            .and_then(|output| {
                let output =
                    output.context("ssh executable is unavailable for file identification")?;
                // The remote shell uses 127 when the optional file command is unavailable.
                Ok((output.status.code() != Some(127)).then_some(output))
            });
        crate::file_info::append(Group::Ssh, details, detection, &entry.path)
    }

    async fn preview(&self, path: &Path, progress: &AtomicU64) -> Result<Prepared> {
        self.trace("READ remote preview metadata", path)?;
        let metadata = self.sftp.fs().metadata(path).await?;
        ensure!(
            metadata.file_type().is_some_and(|kind| kind.is_file()),
            "Select a regular remote file to preview"
        );
        preview::check_size(
            metadata
                .len()
                .context("Remote server did not provide file size; preview refused")?,
        )?;
        self.trace("READ gzip remote preview source", path)?;
        let mut remote_command = b"gzip -c -- ".to_vec();
        remote_command.extend_from_slice(&shlex::bytes::try_quote(path.as_os_str().as_bytes())?);
        let mut command = tokio::process::Command::new("ssh");
        command
            .args(["-T", "-o", "BatchMode=yes", "-S"])
            .arg(&self.control)
            .args(["--", &self.host])
            .arg(std::ffi::OsString::from_vec(remote_command));
        preview::download(&mut command, path, progress).await
    }

    async fn copy_transfer(
        &self,
        transfer: Transfer,
        progress: &Reporter,
        staging: &mut Option<StagedCopy>,
    ) -> Result<()> {
        crate::find::validate_names(&transfer.paths)?;
        let direction = transfer.direction;
        let upload = direction == Direction::Upload;
        let (source_endpoint, target_endpoint) = match direction {
            Direction::Upload => (Endpoint::Local, Endpoint::Remote),
            Direction::Download => (Endpoint::Remote, Endpoint::Local),
        };
        let mut overwrite_remaining = None;
        for source in transfer.paths {
            let target = transfer
                .destination
                .join(source.file_name().context("Missing source filename")?);
            let Some(target_is_file) = self.is_regular_file(&target, &target_endpoint).await?
            else {
                self.copy_one(&source, &target, direction, progress, staging, 0)
                    .await?;
                continue;
            };
            ensure!(
                target_is_file
                    && self.is_regular_file(&source, &source_endpoint).await? == Some(true),
                "Destination already exists: {}. Only regular files can be overwritten",
                target.display()
            );
            let overwrite = match overwrite_remaining {
                Some(overwrite) => overwrite,
                None => match progress.overwrite(&target).await? {
                    OverwriteChoice::Yes => true,
                    OverwriteChoice::No => false,
                    choice @ (OverwriteChoice::All | OverwriteChoice::None) => {
                        let overwrite = matches!(choice, OverwriteChoice::All);
                        overwrite_remaining = Some(overwrite);
                        overwrite
                    }
                },
            };
            if !overwrite {
                self.trace("SKIP existing copy destination", &target)?;
                continue;
            }
            ensure!(
                !upload || self.sftp.support_posix_rename(),
                "The SFTP server does not support atomic file replacement"
            );
            progress.item(source.clone())?;
            self.trace("READ copy source", &source)?;
            self.copy_file(
                &source,
                &target,
                direction,
                CopyPlacement::Replace,
                progress,
                staging,
            )
            .await?;
        }
        Ok(())
    }

    async fn is_regular_file(&self, path: &Path, endpoint: &Endpoint) -> Result<Option<bool>> {
        self.trace("READ copy metadata", path)?;
        if matches!(endpoint, Endpoint::Remote) {
            return match self.sftp.fs().symlink_metadata(path).await {
                Ok(meta) => Ok(Some(
                    meta.file_type()
                        .context("SFTP server omitted file type")?
                        .is_file(),
                )),
                Err(openssh_sftp_client::Error::SftpError(
                    openssh_sftp_client::error::SftpErrorKind::NoSuchFile,
                    _,
                )) => Ok(None),
                Err(error) => Err(error.into()),
            };
        }
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(meta.is_file())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn remove_staging(&self, staged: &StagedCopy) -> Result<()> {
        let payload = staged.directory.join("payload");
        self.trace("REMOVE copy staging payload", &payload)?;
        match staged.direction {
            Direction::Upload => match self.sftp.fs().remove_file(&payload).await {
                Ok(())
                | Err(openssh_sftp_client::Error::SftpError(
                    openssh_sftp_client::error::SftpErrorKind::NoSuchFile,
                    _,
                )) => {}
                Err(error) => return Err(error.into()),
            },
            Direction::Download => match fs::remove_file(&payload) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            },
        }
        self.remove_staging_dir(staged).await
    }

    async fn remove_staging_dir(&self, staged: &StagedCopy) -> Result<()> {
        self.trace("REMOVE copy staging directory", &staged.directory)?;
        match staged.direction {
            Direction::Upload => match self.sftp.fs().remove_dir(&staged.directory).await {
                Ok(())
                | Err(openssh_sftp_client::Error::SftpError(
                    openssh_sftp_client::error::SftpErrorKind::NoSuchFile,
                    _,
                )) => Ok(()),
                Err(error) => Err(error.into()),
            },
            Direction::Download => match fs::remove_dir(&staged.directory) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            },
        }
    }

    fn copy_one<'a>(
        &'a self,
        source: &'a Path,
        target: &'a Path,
        direction: Direction,
        progress: &'a Reporter,
        staging: &'a mut Option<StagedCopy>,
        depth: usize,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            ensure!(
                depth < 512,
                "Directory nesting exceeds transfer depth limit"
            );
            progress.item(source.into())?;
            self.trace("READ copy source", source)?;
            self.trace("WRITE copy destination", target)?;
            match direction {
                Direction::Upload => {
                    let meta = fs::symlink_metadata(source)?;
                    if meta.is_symlink() {
                        self.sftp
                            .fs()
                            .symlink(fs::read_link(source)?, target)
                            .await?;
                    } else if meta.is_dir() {
                        self.sftp.fs().create_dir(target).await?; // Refuse merges into existing folders.
                        for child in fs::read_dir(source)? {
                            let child = child?;
                            self.copy_one(
                                &child.path(),
                                &target.join(child.file_name()),
                                direction,
                                progress,
                                staging,
                                depth + 1,
                            )
                            .await?;
                        }
                    } else {
                        ensure!(
                            meta.is_file(),
                            "Only regular files, folders, and symlinks can be copied"
                        );
                        self.copy_file(
                            source,
                            target,
                            direction,
                            CopyPlacement::New,
                            progress,
                            staging,
                        )
                        .await?;
                    }
                }
                Direction::Download => {
                    let meta = self.sftp.fs().symlink_metadata(source).await?;
                    let kind = meta.file_type().context("SFTP server omitted file type")?;
                    if kind.is_symlink() {
                        symlink(self.sftp.fs().read_link(source).await?, target)?;
                    } else if kind.is_dir() {
                        fs::create_dir(target)?;
                        let mut directory =
                            Box::pin(self.sftp.fs().open_dir(source).await?.read_dir());
                        while let Some(child) = directory.next().await {
                            let child = child?;
                            if child.filename() == Path::new(".")
                                || child.filename() == Path::new("..")
                            {
                                continue;
                            }
                            ensure!(
                                child.filename().components().count() == 1
                                    && !child.filename().is_absolute(),
                                "Invalid remote filename"
                            );
                            self.copy_one(
                                &source.join(child.filename()),
                                &target.join(child.filename()),
                                direction,
                                progress,
                                staging,
                                depth + 1,
                            )
                            .await?;
                        }
                    } else {
                        ensure!(
                            kind.is_file(),
                            "Only regular files, folders, and symlinks can be copied"
                        );
                        self.copy_file(
                            source,
                            target,
                            direction,
                            CopyPlacement::New,
                            progress,
                            staging,
                        )
                        .await?;
                    }
                }
            }
            Ok(())
        })
    }

    async fn copy_file(
        &self,
        source: &Path,
        target: &Path,
        direction: Direction,
        placement: CopyPlacement,
        progress: &Reporter,
        staging: &mut Option<StagedCopy>,
    ) -> Result<()> {
        ensure!(
            source.is_absolute() && target.is_absolute(),
            "SCP requires absolute copy paths"
        );
        let directory = target
            .parent()
            .context("Destination has no parent directory")?
            .join(format!(
                ".vimdir-copy-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
        self.trace("WRITE copy staging directory", &directory)?;
        match direction {
            Direction::Upload => {
                self.sftp
                    .fs()
                    .dir_builder()
                    .permissions(0o700.into())
                    .create(&directory)
                    .await?;
            }
            Direction::Download => fs::DirBuilder::new().mode(0o700).create(&directory)?,
        }
        let staged = staging.insert(StagedCopy {
            directory,
            direction,
            scp: None,
        });
        let payload = staged.directory.join("payload");
        self.trace("WRITE copy staging payload", &payload)?;

        // Pre-create the private payload with the usual destination permissions.
        let local_output = match direction {
            Direction::Upload => {
                self.sftp
                    .options()
                    .write(true)
                    .create_new(true)
                    .open(&payload)
                    .await?
                    .close()
                    .await?;
                None
            }
            Direction::Download => Some(fs::File::create_new(&payload)?),
        };
        self.run_scp(source, &payload, staged).await?;
        let size_bytes = if let Some(output) = local_output {
            output.sync_all()?;
            Some(output.metadata()?.len())
        } else {
            self.sftp.fs().metadata(&payload).await?.len()
        };
        ensure!(
            !progress.cancel.load(Ordering::Relaxed),
            "Operation cancelled; partial work may remain"
        );
        self.trace("PUBLISH copy destination", target)?;
        match (direction, placement) {
            (Direction::Upload, CopyPlacement::New) => {
                self.rename_no_replace(&payload, target).await?
            }
            (Direction::Upload, CopyPlacement::Replace) => {
                self.sftp.fs().rename(&payload, target).await?
            }
            (Direction::Download, CopyPlacement::New) => {
                files::rename_entry(&payload, target, Group::Ssh)?
            }
            (Direction::Download, CopyPlacement::Replace) => fs::rename(&payload, target)?,
        }
        if let Some(size_bytes) = size_bytes {
            progress.bytes.fetch_add(size_bytes, Ordering::Relaxed);
        }
        self.remove_staging_dir(staged).await?;
        *staging = None;
        Ok(())
    }

    async fn run_scp(&self, source: &Path, payload: &Path, staged: &mut StagedCopy) -> Result<()> {
        let mut command = tokio::process::Command::new("scp");
        // Select the SFTP protocol explicitly. Keep SSH on PATH, as in the browser.
        command.args([
            "-s",
            "-B",
            "-S",
            "ssh",
            "-o",
            "ControlPath=${VIMDIR_SCP_CONTROL}",
            "--",
        ]);
        command.env("VIMDIR_SCP_CONTROL", &self.control);
        match staged.direction {
            Direction::Upload => command
                .arg(source)
                .arg(self.scp_path(payload, Direction::Upload)),
            Direction::Download => command
                .arg(self.scp_path(source, Direction::Download))
                .arg(payload),
        };
        let child = staged.scp.insert(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .process_group(0)
                .kill_on_drop(true)
                .spawn()
                .context("Could not start scp; install OpenSSH 9.0 or later")?,
        );
        let stderr = child
            .stderr
            .take()
            .context("Missing scp diagnostics pipe")?;
        let (status, diagnostics) = tokio::try_join!(
            async { child.wait().await.context("Wait for scp") },
            preview::diagnostics(stderr)
        )?;
        staged.scp = None;
        ensure!(
            status.success(),
            "scp exited with {status}: {}",
            diagnostics.trim()
        );
        Ok(())
    }

    fn scp_path(&self, path: &Path, direction: Direction) -> std::ffi::OsString {
        let (user, host) = self
            .host
            .split_at(self.host.rfind('@').map_or(0, |index| index + 1));
        let mut remote = if host.contains(':') && !host.starts_with('[') {
            format!("{user}[{host}]:").into_bytes()
        } else {
            format!("{}:", self.host).into_bytes()
        };
        for &byte in path.as_os_str().as_bytes() {
            // Only a remote source is interpreted as a glob by scp.
            if direction == Direction::Download && matches!(byte, b'\\' | b'*' | b'?' | b'[' | b']')
            {
                remote.push(b'\\');
            }
            remote.push(byte);
        }
        std::ffi::OsString::from_vec(remote)
    }

    fn remove_one<'a>(
        &'a self,
        path: &'a Path,
        progress: &'a Reporter,
        depth: usize,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            ensure!(
                depth < 512,
                "Directory nesting exceeds deletion depth limit"
            );
            self.trace("REMOVE SFTP entry", path)?;
            progress.item(path.into())?;
            let meta = self.sftp.fs().symlink_metadata(path).await?;
            if meta
                .file_type()
                .context("SFTP server omitted file type")?
                .is_dir()
            {
                let mut entries = Box::pin(self.sftp.fs().open_dir(path).await?.read_dir());
                while let Some(item) = entries.next().await {
                    let item = item?;
                    if item.filename() == Path::new(".") || item.filename() == Path::new("..") {
                        continue;
                    }
                    ensure!(
                        item.filename().components().count() == 1 && !item.filename().is_absolute(),
                        "Invalid remote filename"
                    );
                    self.remove_one(&path.join(item.filename()), progress, depth + 1)
                        .await?;
                }
                self.sftp.fs().remove_dir(path).await?;
            } else {
                self.sftp.fs().remove_file(path).await?;
            }
            Ok(())
        })
    }

    // The high-level library automatically uses POSIX rename, which overwrites.
    // Use standard SFTP v3 RENAME for its no-replacement contract instead.
    pub(crate) async fn rename_no_replace(&self, source: &Path, target: &Path) -> Result<()> {
        let mut child = tokio::process::Command::new("ssh")
            .args(["-T", "-o", "BatchMode=yes", "-S"])
            .arg(&self.control)
            .args(["-s", "--", &self.host, "sftp"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        async fn packet(output: &mut tokio::process::ChildStdout) -> Result<Vec<u8>> {
            let length = output.read_u32().await?;
            ensure!(length <= 65536, "Oversized SFTP response");
            let mut data = vec![0; length as usize];
            output.read_exact(&mut data).await?;
            Ok(data)
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            input.write_all(&[0,0,0,5,1,0,0,0,3]).await?;
            let version = packet(&mut output).await?;
            ensure!(version.len() >= 5 && version[..5] == [2,0,0,0,3], "Expected SFTP v3 server");
            let mut request = vec![18,0,0,0,1];
            for path in [source, target] {
                let bytes = path.as_os_str().as_bytes();
                request.extend_from_slice(&u32::try_from(bytes.len())?.to_be_bytes());
                request.extend_from_slice(bytes);
            }
            input.write_u32(u32::try_from(request.len())?).await?;
            input.write_all(&request).await?;
            let response = packet(&mut output).await?;
            ensure!(response.len() >= 9 && response[..5] == [101,0,0,0,1], "Invalid SFTP rename response");
            let code = u32::from_be_bytes(response[5..9].try_into()?);
            ensure!(code == 0, "SFTP rename refused (status {code}); destination may exist, cross filesystems, or lack permissions");
            Ok::<_, anyhow::Error>(())
        }).await.context("SFTP rename timed out")??;
        drop(input);
        child.wait().await?;
        Ok(())
    }

    pub fn rsync(&self, dialog: &SyncDialog, run: SyncRun) -> Result<Command> {
        let mut command = Command::new("rsync");
        command.args(["--secluded-args", "--itemize-changes", "--info=progress2"]);
        if dialog.archive {
            command.arg("-a");
        } else {
            command.args(["-r", "-l", "-t"]);
        }
        if dialog.update {
            command.arg("-u");
        }
        if dialog.compress {
            command.arg("-z");
        }
        if dialog.delete {
            command.arg("--delete-delay");
        }
        if matches!(run, SyncRun::Preview) {
            command.arg("--dry-run");
        }
        let shell = shlex::try_join([
            "ssh",
            "-S",
            self.control.to_str().context("Invalid SSH control path")?,
        ])?;
        // rsync expands remote-source glob patterns even with --secluded-args.
        // Change directory using a quoted remote shell word, then transfer ./.
        let path = dialog
            .remote
            .to_str()
            .context("Rsync requires a UTF-8 remote directory; use SFTP copy for other names")?;
        let remote_program = format!("cd -- {} && exec rsync", shlex::try_quote(path)?);
        command.args(["--rsync-path", &remote_program, "-e", &shell, "--"]);
        let local = dialog.local.join("");
        let remote = format!("{}:./", self.host);
        match dialog.direction {
            Direction::Upload => {
                command.arg(local).arg(remote);
            }
            Direction::Download => {
                command.arg(remote).arg(local);
            }
        }
        Ok(command)
    }
}
