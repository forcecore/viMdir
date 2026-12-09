//! Headless archive jobs and destination-local staging for local and SSH panes.
use crate::{
    compress::{self, Compression, FORMATS, GZIP, GZIP_INPUT_ERROR},
    files,
    logging::{self, Group},
    remote::{Job, Outcome, Remote, Reporter},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::StreamExt;
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::DirBuilderExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;

pub enum Operation {
    Compress(Compression, PathBuf),
    Extract(Vec<PathBuf>),
}

pub enum Completion {
    Compressed(PathBuf),
    Extracted,
}

pub fn start(remote: Option<Arc<Remote>>, operation: Operation) -> Result<Job> {
    let description = match operation {
        Operation::Compress(..) => "Compressing",
        Operation::Extract(..) => "Extracting",
    };
    Job::start(description.into(), move |reporter| {
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(Backend(remote.as_deref()).run(operation, reporter));
        Ok(Outcome::Archive(result))
    })
}

struct Backend<'a>(Option<&'a Remote>);

impl Backend<'_> {
    async fn run(&self, operation: Operation, reporter: &Reporter) -> Result<Completion> {
        match operation {
            Operation::Compress(dialog, destination) => {
                reporter.item(destination.clone())?;
                self.compress(&dialog, &destination, reporter).await?;
                Ok(Completion::Compressed(destination))
            }
            Operation::Extract(paths) => {
                for path in paths {
                    reporter.item(path.clone())?;
                    self.extract(&path, reporter)
                        .await
                        .with_context(|| format!("Extract {}", path.display()))?;
                }
                Ok(Completion::Extracted)
            }
        }
    }

    async fn compress(
        &self,
        dialog: &Compression,
        destination: &Path,
        reporter: &Reporter,
    ) -> Result<()> {
        self.require_absent(destination).await?;
        let extension = FORMATS[dialog.format];
        let mut relative = Vec::with_capacity(dialog.targets.len());
        for path in &dialog.targets {
            self.trace("READ compression input", path)?;
            let name = path
                .strip_prefix(&dialog.directory)
                .context("Compression input is outside the browsed directory")?;
            ensure!(
                !name.as_os_str().is_empty()
                    && name
                        .components()
                        .all(|part| matches!(part, Component::Normal(_))),
                "Invalid archive input path: {}",
                path.display()
            );
            relative.push(name);
        }
        if extension == GZIP {
            ensure!(
                dialog.targets.len() == 1 && self.regular_file(&dialog.targets[0]).await?,
                "{GZIP_INPUT_ERROR}"
            );
        }
        let stage = self.make_stage(&dialog.directory, "compress").await?;
        let result = async {
            let output = stage.join(destination.file_name().context("Archive has no filename")?);
            let (command, stdout) = compression_command(extension, &relative, &output);
            self.trace("WRITE staged archive", &output)?;
            self.run_tool(command, &dialog.directory, stdout).await?;
            reporter.check_cancelled()?;
            self.check_archive(&output).await?;
            self.publish(&output, destination).await
        }
        .await;
        self.finish_stage(&stage, result).await
    }

    async fn extract(&self, archive: &Path, reporter: &Reporter) -> Result<()> {
        let parent = archive
            .parent()
            .context("Archive needs a parent directory")?;
        let name = archive.file_name().context("Archive has no filename")?;
        let (kind, stem) = extraction_format(name);
        let stage = self.make_stage(parent, "extract").await?;
        let result = async {
            let contents = stage.join("contents");
            self.mkdir(&contents, 0o755).await?;
            self.trace("READ extraction archive", archive)?;
            self.trace("WRITE staged extraction", &contents)?;
            let (command, stdout) = match kind {
                ExtractWith::Tar => {
                    let mut command = Command::new("tar");
                    command.args([
                        "--no-same-owner",
                        "--no-same-permissions",
                        "--no-overwrite-dir",
                        "-xf",
                    ]);
                    command.arg(archive);
                    (command, None)
                }
                ExtractWith::Unzip => {
                    let mut command = Command::new("unzip");
                    // Info-ZIP interprets wildcards in the archive filename.
                    // Give it a fixed relative name inside private staging.
                    let link = stage.join("input.zip");
                    self.trace("WRITE staged ZIP reference", &link)?;
                    if let Some(remote) = self.0 {
                        remote.archive_fs().symlink(archive, &link).await?;
                    } else {
                        std::os::unix::fs::symlink(archive, &link)?;
                    }
                    command.args(["-qq", "-o", "../input.zip"]);
                    (command, None)
                }
                ExtractWith::SevenZip => {
                    let mut command = seven_zip();
                    command.args(["x", "-y", "-spd", "--"]).arg(archive);
                    (command, None)
                }
                ExtractWith::Gzip => {
                    let mut command = Command::new("gzip");
                    command.args(["-d", "-c", "--"]).arg(archive);
                    (command, Some(contents.join(stem)))
                }
            };
            if let Some(path) = &stdout {
                self.trace("WRITE staged decompression", path)?;
            }
            self.run_tool(command, &contents, stdout).await?;
            reporter.check_cancelled()?;
            if let Some(entry) = self.single_entry(&contents).await? {
                self.publish(&contents.join(&entry), &parent.join(&entry))
                    .await
            } else {
                self.publish(&contents, &parent.join(stem)).await
            }
        }
        .await;
        self.finish_stage(&stage, result).await
    }

    fn trace(&self, action: &str, path: &Path) -> Result<()> {
        let action = match self.0 {
            Some(remote) => format!("{action} on {}", remote.host),
            None => action.into(),
        };
        logging::trace(Group::Archives, &action, path)
    }

    async fn require_absent(&self, path: &Path) -> Result<()> {
        match self.0 {
            Some(remote) => remote.require_absent(path).await,
            None => compress::require_absent(path),
        }
    }

    async fn regular_file(&self, path: &Path) -> Result<bool> {
        match self.0 {
            Some(remote) => Ok(remote
                .archive_fs()
                .symlink_metadata(path)
                .await?
                .file_type()
                .context("SFTP server omitted file type")?
                .is_file()),
            None => Ok(fs::symlink_metadata(path)?.is_file()),
        }
    }

    async fn make_stage(&self, parent: &Path, label: &str) -> Result<PathBuf> {
        let stage = parent.join(format!(
            ".vimdir-{label}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        self.mkdir(&stage, 0o700).await?;
        Ok(stage)
    }

    async fn mkdir(&self, path: &Path, mode: u16) -> Result<()> {
        self.trace("WRITE archive staging directory", path)?;
        match self.0 {
            Some(remote) => remote
                .archive_fs()
                .dir_builder()
                .permissions(mode.into())
                .create(path)
                .await
                .map_err(anyhow::Error::from),
            None => fs::DirBuilder::new()
                .mode(mode.into())
                .create(path)
                .map_err(anyhow::Error::from),
        }
        .with_context(|| format!("Create archive staging directory {}", path.display()))
    }

    async fn check_archive(&self, path: &Path) -> Result<()> {
        self.trace("READ completed archive", path)?;
        let valid = match self.0 {
            Some(remote) => {
                let metadata = remote
                    .archive_fs()
                    .symlink_metadata(path)
                    .await
                    .with_context(|| format!("Backend did not create {}", path.display()))?;
                metadata.file_type().is_some_and(|kind| kind.is_file())
                    && metadata.len().is_some_and(|len| len > 0)
            }
            None => {
                let metadata = fs::symlink_metadata(path)
                    .with_context(|| format!("Backend did not create {}", path.display()))?;
                metadata.is_file() && metadata.len() > 0
            }
        };
        ensure!(valid, "Backend did not produce a nonempty regular archive");
        if self.0.is_none() {
            self.trace("SYNC completed archive", path)?;
            fs::File::open(path)?.sync_all()?;
        }
        Ok(())
    }

    // Examine only two entries. Reading the extracted names avoids parsing
    // backend listings, including ambiguous quoting and implicit directories.
    async fn single_entry(&self, path: &Path) -> Result<Option<OsString>> {
        self.trace("READ top-level extracted entries", path)?;
        let mut first = None;
        if let Some(remote) = self.0 {
            let mut entries = Box::pin(remote.archive_fs().open_dir(path).await?.read_dir());
            while let Some(entry) = entries.next().await {
                let entry = entry?;
                let name = entry.filename();
                if matches!(name.as_os_str().as_bytes(), b"." | b"..") {
                    continue;
                }
                let mut parts = name.components();
                ensure!(
                    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none(),
                    "Invalid SFTP archive entry"
                );
                if first.replace(name.as_os_str().to_owned()).is_some() {
                    return Ok(None);
                }
            }
        } else {
            let mut entries = fs::read_dir(path)?;
            first = entries.next().transpose()?.map(|entry| entry.file_name());
            if entries.next().transpose()?.is_some() {
                return Ok(None);
            }
        }
        Ok(Some(first.context("Archive contains no entries")?))
    }

    async fn publish(&self, source: &Path, target: &Path) -> Result<()> {
        self.trace("PUBLISH staged archive contents", source)?;
        self.trace("WRITE archive destination", target)?;
        match self.0 {
            Some(remote) => remote.rename_no_replace(source, target).await,
            None => files::rename_entry(source, target, Group::Archives),
        }
        .with_context(|| {
            format!(
                "Could not publish {}; check for an existing entry",
                target.display()
            )
        })
    }

    async fn finish_stage(&self, stage: &Path, result: Result<()>) -> Result<()> {
        let cleanup = async {
            self.trace("REMOVE archive staging directory", stage)?;
            if self.0.is_some() {
                let mut command = Command::new("rm");
                command.args(["-rf", "--"]).arg(stage);
                self.run_tool(command, Path::new("/"), None).await
            } else {
                fs::remove_dir_all(stage).map_err(anyhow::Error::from)
            }
        }
        .await;
        cleanup.with_context(|| match &result {
            Ok(()) => format!(
                "Archive operation finished but could not remove {}",
                stage.display()
            ),
            Err(error) => format!("{error:#}; could not remove {}", stage.display()),
        })?;
        result
    }

    async fn run_tool(
        &self,
        mut tool: Command,
        cwd: &Path,
        stdout_path: Option<PathBuf>,
    ) -> Result<()> {
        let name = tool.get_program().to_string_lossy().into_owned();
        let overrides = ["TAR_OPTIONS", "ZIPOPT", "UNZIP", "UNZIPOPT", "GZIP"];
        let mut command = if let Some(remote) = self.0 {
            // OpenSSH passes one command string to the login shell. Quote every
            // path and argument as bytes, including names outside UTF-8.
            let mut script = b"unset TAR_OPTIONS ZIPOPT UNZIP UNZIPOPT GZIP; cd ".to_vec();
            script.extend_from_slice(&shlex::bytes::try_quote(cwd.as_os_str().as_bytes())?);
            script.extend_from_slice(b" && exec");
            for arg in std::iter::once(tool.get_program()).chain(tool.get_args()) {
                script.push(b' ');
                script.extend_from_slice(&shlex::bytes::try_quote(arg.as_bytes())?);
            }
            if let Some(path) = &stdout_path {
                script.extend_from_slice(b" > ");
                script.extend_from_slice(&shlex::bytes::try_quote(path.as_os_str().as_bytes())?);
            }
            let mut command = remote.archive_command(&OsString::from_vec(script));
            command.stdout(Stdio::null());
            command
        } else {
            tool.current_dir(cwd);
            for key in overrides {
                tool.env_remove(key);
            }
            let stdout = match stdout_path {
                Some(path) => Stdio::from(fs::File::create_new(path)?),
                None => Stdio::null(),
            };
            tool.stdout(stdout);
            tokio::process::Command::from(tool)
        };
        let mut child = match command
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
        {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                bail!("Install {name} and ensure it is available on PATH")
            }
            result => result.with_context(|| format!("Start {name}"))?,
        };
        let mut stderr = child.stderr.take().context("Missing backend stderr")?;
        let mut diagnostic = Vec::new();
        (&mut stderr)
            .take(4096)
            .read_to_end(&mut diagnostic)
            .await?;
        tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await?;
        let status = child.wait().await?;
        ensure!(
            status.success(),
            "{name} exited with {status}. {}",
            String::from_utf8_lossy(&diagnostic).trim()
        );
        Ok(())
    }
}

fn seven_zip() -> Command {
    let mut command = Command::new("7z");
    command.args(["-bso0", "-bsp0", "-bse2"]);
    command
}

fn compression_command(
    extension: &str,
    relative: &[&Path],
    output: &Path,
) -> (Command, Option<PathBuf>) {
    match extension {
        ".tar.zst" | ".tar.gz" => {
            let mut command = Command::new("tar");
            command
                .arg(if extension == ".tar.zst" {
                    "--zstd"
                } else {
                    "-z"
                })
                .arg("-cf")
                .arg(output)
                .arg("--")
                .args(relative);
            (command, None)
        }
        ".zip" => {
            let mut command = Command::new("zip");
            command
                .args(["-q", "-r", "-y", "-nw", "-MM"])
                .arg(output)
                .arg("--")
                .args(relative.iter().map(|path| Path::new(".").join(path)));
            (command, None)
        }
        ".7z" => {
            let mut command = seven_zip();
            command
                .args(["a", "-t7z", "-snl", "-spd", "--"])
                .arg(output);
            command.args(relative.iter().map(|path| Path::new(".").join(path)));
            (command, None)
        }
        GZIP => {
            let mut command = Command::new("gzip");
            command
                .args(["-n", "-c", "--"])
                .args(relative.iter().map(|path| Path::new(".").join(path)));
            (command, Some(output.to_owned()))
        }
        _ => unreachable!("Unknown compression format"),
    }
}

enum ExtractWith {
    Tar,
    Unzip,
    SevenZip,
    Gzip,
}

fn extraction_format(name: &OsStr) -> (ExtractWith, &OsStr) {
    let bytes = name.as_bytes();
    let lower = bytes.to_ascii_lowercase();
    for (kind, suffixes) in [
        (
            ExtractWith::Tar,
            &[
                ".tar.zst",
                ".tar.gz",
                ".tar.bz2",
                ".tar.xz",
                ".tar.lz",
                ".tar.lzma",
                ".tar.z",
                ".tgz",
                ".tbz2",
                ".tbz",
                ".txz",
                ".tzst",
                ".tar",
            ][..],
        ),
        (ExtractWith::Unzip, &[".zip"][..]),
        (ExtractWith::Gzip, &[GZIP][..]),
    ] {
        for suffix in suffixes {
            if !lower.ends_with(suffix.as_bytes()) {
                continue;
            }
            let stem = &bytes[..bytes.len() - suffix.len()];
            if !matches!(stem, b"" | b"." | b"..") {
                return (kind, OsStr::from_bytes(stem));
            }
            return (kind, OsStr::new("archive"));
        }
    }
    let stem = Path::new(name).file_stem().unwrap_or(name);
    (ExtractWith::SevenZip, stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_never_replaces_a_destination_created_while_compressing() -> Result<()> {
        let directory = files::temp_dir()?.join(format!(
            "vd-publish-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&directory)?;
        let result = tokio::runtime::Builder::new_current_thread()
            .build()?
            .block_on(async {
                let backend = Backend(None);
                let stage = backend.make_stage(&directory, "compress").await?;
                let destination = directory.join("result.zip");
                let staged = stage.join("result.zip");
                eprintln!("Writing {} and {}", staged.display(), destination.display());
                fs::write(&staged, b"new archive")?;
                backend.require_absent(&destination).await?;
                fs::write(&destination, b"existing archive")?;
                assert!(backend.publish(&staged, &destination).await.is_err());
                eprintln!("Reading preserved destination {}", destination.display());
                assert_eq!(fs::read(&destination)?, b"existing archive");
                fs::remove_file(&destination)?;
                backend.publish(&staged, &destination).await?;
                backend.finish_stage(&stage, Ok(())).await?;
                eprintln!(
                    "Reading newly published destination {}",
                    destination.display()
                );
                assert_eq!(fs::read(&destination)?, b"new archive");
                Ok(())
            });
        eprintln!("Removing publication fixture {}", directory.display());
        fs::remove_dir_all(directory)?;
        result
    }
}
