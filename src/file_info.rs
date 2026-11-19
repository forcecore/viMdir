//! Optional file(1) descriptions with bounded output and execution time.
use crate::logging::{self, Group};
use anyhow::{Context, Result, ensure};
use std::{
    io::ErrorKind,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const OUTPUT_LIMIT_BYTES: u64 = 8_192;
const TIMEOUT_S: u64 = 10;

async fn read_output(pipe: impl AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    pipe.take(OUTPUT_LIMIT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    ensure!(
        bytes.len() as u64 <= OUTPUT_LIMIT_BYTES,
        "file identification output exceeds {OUTPUT_LIMIT_BYTES} bytes"
    );
    Ok(bytes)
}

pub async fn capture(command: &mut Command) -> Result<Option<Output>> {
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => child,
        // file(1) is optional; callers explicitly show and log its absence.
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Start file identification"),
    };
    let stdout = child
        .stdout
        .take()
        .context("File identification stdout missing")?;
    let stderr = child
        .stderr
        .take()
        .context("File identification stderr missing")?;
    tokio::time::timeout(Duration::from_secs(TIMEOUT_S), async {
        let (stdout, stderr) = tokio::try_join!(read_output(stdout), read_output(stderr))?;
        Ok(Some(Output {
            status: child.wait().await?,
            stdout,
            stderr,
        }))
    })
    .await
    .context("File identification timed out")?
}

pub fn append(
    group: Group,
    mut details: String,
    detection: Result<Option<Output>>,
    path: &Path,
) -> Result<String> {
    let description = (|| -> Result<Option<String>> {
        let Some(output) = detection? else {
            return Ok(None);
        };
        ensure!(
            output.status.success(),
            "Identification command exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let text = String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned();
        ensure!(!text.is_empty(), "file returned an empty description");
        Ok(Some(text))
    })();
    details.push_str("\n\nFile type (file):\n");
    match description {
        Ok(Some(text)) => details.push_str(&text),
        Ok(None) => {
            logging::trace(
                group,
                "SKIP optional file identification: file is unavailable",
                path,
            )?;
            details.push_str("Unavailable: file is not installed or cannot be run.");
        }
        Err(error) => {
            let message = format!("[VIMDIR-14] {error:#}");
            logging::error(group, &message, path)?;
            details.push_str(&message);
        }
    }
    Ok(details)
}

pub fn local(details: String, path: &Path) -> Result<String> {
    logging::trace(Group::Files, "READ file identification", path)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let mut command = Command::new("file");
    command.args(["--brief", "--"]).arg(path);
    append(
        Group::Files,
        details,
        runtime.block_on(capture(&mut command)),
        path,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_identification_limits_both_streams_and_preserves_metadata_on_failure() -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "printf known-description"]);
            let output = capture(&mut command).await?.unwrap();
            let details = append(
                Group::Files,
                "existing metadata".into(),
                Ok(Some(output)),
                Path::new("/fixture"),
            )?;
            assert!(details.contains("existing metadata"));
            assert!(details.contains("known-description"));
            for script in ["printf '%8193s' x", "printf '%8193s' x >&2"] {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", script]);
                let result = capture(&mut command).await;
                assert!(result.is_err());
                let details = append(
                    Group::Files,
                    "existing metadata".into(),
                    result,
                    Path::new("/fixture"),
                )?;
                assert!(details.contains("existing metadata"));
                assert!(details.contains("[VIMDIR-14]"));
                assert!(details.contains("exceeds"));
            }
            let mut missing = Command::new("/no-vimdir-file-identification-executable");
            let output = capture(&mut missing).await?;
            assert!(output.is_none());
            let details = append(
                Group::Files,
                "existing metadata".into(),
                Ok(output),
                Path::new("/fixture"),
            )?;
            assert!(details.contains("Unavailable"));
            assert!(details.contains("existing metadata"));
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "printf 'fixture failure' >&2; exit 23"]);
            let details = append(
                Group::Files,
                "existing metadata".into(),
                capture(&mut command).await,
                Path::new("/fixture"),
            )?;
            assert!(details.contains("[VIMDIR-14]"));
            assert!(details.contains("fixture failure"));
            assert!(details.contains("existing metadata"));
            Ok::<_, anyhow::Error>(())
        })
    }
}
