//! Private compressed remote previews, bounded independently of remote metadata.
use crate::files;
use crate::logging::{self, Group};
use anyhow::{Context, Result, ensure};
use std::{
    fmt, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, process::Command};

pub const LIMIT_BYTES: u64 = 10_000_000;
const COMPRESSED_LIMIT_BYTES: u64 = LIMIT_BYTES + 65_536;

#[derive(Debug)]
pub struct TooLarge;

impl fmt::Display for TooLarge {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Remote preview requires a file smaller than 10 MB (10,000,000 bytes). Files at or above that limit cannot be previewed.")
    }
}

impl std::error::Error for TooLarge {}

pub struct Prepared {
    directory: Option<PathBuf>,
    pub path: PathBuf,
    compressed: PathBuf,
}

pub fn check_size(size_bytes: u64) -> Result<()> {
    if size_bytes >= LIMIT_BYTES {
        return Err(TooLarge.into());
    }
    Ok(())
}

impl Prepared {
    fn new(source: &Path) -> Result<Self> {
        let name = source.file_name().context("Preview needs a filename")?;
        let directory = files::temp_dir()?.join(format!(
            "vimdir-preview-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::Ssh, "WRITE remote preview folder", &directory)?;
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        let prepared = Self {
            path: directory.join("view").join(name),
            compressed: directory.join("download.gz"),
            directory: Some(directory.clone()),
        };
        logging::trace(
            Group::Ssh,
            "WRITE remote preview content folder",
            &directory.join("view"),
        )?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(directory.join("view"))?;
        Ok(prepared)
    }

    pub fn remove(mut self) -> Result<()> {
        let directory = self.directory.as_ref().context("Preview already removed")?;
        logging::trace(Group::Ssh, "REMOVE remote preview folder", directory)?;
        fs::remove_dir_all(directory)
            .with_context(|| format!("Remove remote preview folder {}", directory.display()))?;
        self.directory = None;
        Ok(())
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let Some(directory) = self.directory.take() else {
            return;
        };
        let _ = logging::trace(
            Group::Ssh,
            "REMOVE cancelled/failed remote preview folder",
            &directory,
        );
        if let Err(error) = fs::remove_dir_all(&directory) {
            let _ = logging::error(
                Group::Ssh,
                &format!("[VIMDIR-11] Preview cleanup failed: {error}"),
                &directory,
            );
        }
    }
}

// Stderr is drained concurrently so neither gzip nor ssh can block on a full
// error pipe. Retain a bounded diagnostic prefix rather than unbounded output.
async fn diagnostics(mut stderr: tokio::process::ChildStderr) -> Result<String> {
    let mut buffer = [0u8; 4096];
    let mut retained = Vec::new();
    loop {
        let count = stderr.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let keep = count.min(8192usize.saturating_sub(retained.len()));
        retained.extend_from_slice(&buffer[..keep]);
    }
    Ok(String::from_utf8_lossy(&retained).into_owned())
}

async fn stream_to_file(
    command: &mut Command,
    path: &Path,
    limit_bytes: u64,
    progress: &AtomicU64,
) -> Result<u64> {
    logging::trace(Group::Ssh, "WRITE remote preview file", path)?;
    let mut destination = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context(
            "Could not start remote preview command; gzip must be installed locally and remotely",
        )?;
    let errors = tokio::spawn(diagnostics(child.stderr.take().unwrap()));
    let mut output = child.stdout.take().unwrap();
    let mut buffer = [0u8; 65536];
    let mut size_bytes = 0u64;
    let transfer = async {
        loop {
            let count = output.read(&mut buffer).await?;
            if count == 0 {
                break;
            }
            size_bytes += count as u64;
            if size_bytes >= limit_bytes {
                return Err(TooLarge.into());
            }
            destination.write_all(&buffer[..count])?;
            progress.fetch_add(count as u64, Ordering::Relaxed);
        }
        let status = child.wait().await?;
        let errors = errors
            .await
            .context("Preview diagnostics worker failed")??;
        ensure!(
            status.success(),
            "Compressed preview command exited with {status}: {errors}"
        );
        destination.sync_all()?;
        Ok(size_bytes)
    };
    tokio::time::timeout(Duration::from_secs(120), transfer)
        .await
        .context("Remote preview timed out; retry or copy the file locally")?
}

pub async fn download(
    command: &mut Command,
    source: &Path,
    progress: &AtomicU64,
) -> Result<Prepared> {
    let prepared = Prepared::new(source)?;
    stream_to_file(
        command,
        &prepared.compressed,
        COMPRESSED_LIMIT_BYTES,
        progress,
    )
    .await
    .context(
        "[VIMDIR-11] Compressed remote download failed; remote shell access and gzip are required",
    )?;
    logging::trace(
        Group::Ssh,
        "READ compressed remote preview",
        &prepared.compressed,
    )?;
    let mut decompress = Command::new("gzip");
    decompress
        .args(["-d", "-c", "--"])
        .arg(&prepared.compressed);
    // The plain output is bounded too: remote size metadata can become stale,
    // and a tiny compressed stream can expand beyond the preview threshold.
    let decoded_bytes = AtomicU64::new(0);
    stream_to_file(&mut decompress, &prepared.path, LIMIT_BYTES, &decoded_bytes)
        .await
        .context("[VIMDIR-11] Remote preview decompression failed")?;
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn compressed_previews_enforce_limits_errors_cancellation_and_cleanup() -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let fixture = Prepared::new(Path::new("source ' 한글.txt"))?;
            let root = fixture.directory.as_ref().unwrap();
            fs::write(&fixture.path, b"independent original payload\n")?;
            let sentinel = root.join("keep");
            fs::write(&sentinel, b"untouched")?;
            let progress = AtomicU64::new(0);
            let mut gzip = Command::new("gzip");
            gzip.args(["-c", "--"]).arg(&fixture.path);
            let prepared = download(&mut gzip, &fixture.path, &progress).await?;
            let cache = prepared.directory.clone().unwrap();
            assert_eq!(fs::read(&prepared.path)?, b"independent original payload\n");
            assert_eq!(&fs::read(&prepared.compressed)?[..2], &[0x1f, 0x8b]);
            assert_eq!(prepared.path.file_name(), fixture.path.file_name());
            assert_eq!(fs::metadata(&cache)?.permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(&prepared.path)?.permissions().mode() & 0o777, 0o600);
            assert!(progress.load(Ordering::Relaxed) > 0);
            prepared.remove()?;
            assert!(!cache.exists());

            let prefix = format!("vimdir-preview-{}-", std::process::id());
            let caches = || -> Result<Vec<PathBuf>> {
                let mut paths = fs::read_dir(files::temp_dir()?)?
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<_>>>()?;
                paths.retain(|path| path.file_name().unwrap().to_string_lossy().starts_with(&prefix));
                paths.sort();
                Ok(paths)
            };
            let baseline = caches()?;
            assert!(check_size(LIMIT_BYTES - 1).is_ok());
            assert!(check_size(LIMIT_BYTES).unwrap_err().is::<TooLarge>());
            assert!(check_size(LIMIT_BYTES + 1).unwrap_err().is::<TooLarge>());
            // Real gzip of a sparse source proves the decompressed bound is
            // independent of compressed transfer size and cached metadata.
            fs::File::options().write(true).open(&fixture.path)?.set_len(LIMIT_BYTES - 1)?;
            let mut gzip = Command::new("gzip");
            gzip.args(["-c", "--"]).arg(&fixture.path);
            let prepared = download(&mut gzip, &fixture.path, &progress).await?;
            assert_eq!(fs::metadata(&prepared.path)?.len(), LIMIT_BYTES - 1);
            prepared.remove()?;
            fs::File::options().write(true).open(&fixture.path)?.set_len(LIMIT_BYTES)?;
            let mut gzip = Command::new("gzip");
            gzip.args(["-c", "--"]).arg(&fixture.path);
            let error = download(&mut gzip, &fixture.path, &progress).await.err().unwrap();
            assert!(error.is::<TooLarge>(), "{error:#}");

            assert_eq!(caches()?, baseline, "Size rejection leaked temporary data");
            for script in ["printf not-gzip", "printf 'gzip: missing' >&2; exit 127"] {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script]);
                assert!(download(&mut command, &fixture.path, &progress).await.is_err());
                assert_eq!(caches()?, baseline, "Failed preview leaked temporary data");
            }
            let mut missing = Command::new(root.join("missing-program"));
            assert!(download(&mut missing, &fixture.path, &progress).await.is_err());
            assert_eq!(caches()?, baseline);

            let started = root.join("started");
            let mut slow = Command::new("/bin/sh");
            slow.args(["-c", "printf ready > \"$1\"; exec /bin/sleep 30", "preview-test"]).arg(&started);
            {
                let pending = download(&mut slow, &fixture.path, &progress);
                tokio::pin!(pending);
                tokio::select! {
                    result = &mut pending => panic!("Slow preview finished: {:?}", result.err()),
                    _ = async {
                        tokio::time::timeout(Duration::from_secs(5), async {
                            while !started.exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
                        }).await.unwrap();
                    } => {}
                }
                assert!(caches()?.len() > baseline.len(), "Cancellation check was vacuous");
            } // Dropping the pending operation is the remote job's Esc path.
            assert_eq!(caches()?, baseline, "Cancelled preview leaked temporary data");
            assert_eq!(fs::read(&sentinel)?, b"untouched");
            fixture.remove()?;
            Ok(())
        })
    }
}
