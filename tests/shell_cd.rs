//! Drives the real binary through a PTY; checks shell cwd and file deletion against the filesystem.
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::fd::FromRawFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Session {
    child: Child,
    terminal: File,
    output: Vec<u8>,
}

impl Session {
    fn launch(shell: &str, root: &Path, marker: &Path) -> Result<Self> {
        let (mut master, mut slave) = (-1, -1);
        let size = libc::winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // Each returned descriptor is owned once, by the corresponding File below.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        };
        ensure!(result == 0, "openpty: {}", std::io::Error::last_os_error());
        let terminal = unsafe { File::from_raw_fd(master) };
        let input = unsafe { File::from_raw_fd(slave) };
        let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
        ensure!(flags >= 0, "F_GETFL failed");
        ensure!(
            unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
            "F_SETFL failed"
        );
        let binary = std::env::var_os("MDIR_TEST_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_mdir")));
        let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/mdir.sh");
        let child = Command::new(shell)
            .arg("-c")
            .arg(
                r#". "$1"
export MDIR_BIN="$2"
export OLDPWD="$3/home"
mdir "$3"
mdir_result=$?
command pwd -P > "$4"
exit "$mdir_result""#,
            )
            .arg("mdir-regression")
            .arg(wrapper)
            .arg(binary)
            .arg(root)
            .arg(marker)
            .env("TERM", "xterm-256color")
            .env("SHELL", shell)
            .env("HOME", root.join("home"))
            .stdin(Stdio::from(input.try_clone()?))
            .stdout(Stdio::from(input.try_clone()?))
            .stderr(Stdio::from(input))
            .spawn()?;
        let mut session = Self {
            child,
            terminal,
            output: Vec::new(),
        };
        session.wait_for(0, b"11CD")?;
        Ok(session)
    }

    fn pump(&mut self) -> Result<()> {
        let mut buffer = [0; 8192];
        loop {
            match self.terminal.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    self.output.extend_from_slice(&buffer[..count]);
                    ensure!(
                        self.output.len() <= 1024 * 1024,
                        "PTY output exceeded probe budget"
                    );
                    // Act as a terminal emulator for Ratatui's initial cursor query.
                    if self.output.ends_with(b"\x1b[6n") {
                        self.terminal.write_all(b"\x1b[1;1R")?;
                    }
                }
                Err(err)
                    if err.kind() == ErrorKind::WouldBlock
                        || err.raw_os_error() == Some(libc::EIO) =>
                {
                    break;
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    fn wait_for(&mut self, start: usize, expected: &[u8]) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            self.pump()?;
            if self.output[start..]
                .windows(expected.len())
                .any(|s| s == expected)
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        bail!(
            "PTY missing {:?}: {}",
            String::from_utf8_lossy(expected),
            String::from_utf8_lossy(&self.output[start..])
        );
    }

    fn shell_command(&mut self, text: &str) -> Result<()> {
        self.terminal.write_all(b"/")?;
        let start = self.output.len();
        self.terminal.write_all(text.as_bytes())?;
        self.terminal.write_all(b"\r")?;
        self.wait_for(start, b"Press Enter to return")?;
        let start = self.output.len();
        self.terminal.write_all(b"\r")?;
        self.wait_for(start, b"11CD")?;
        // Close an expected error dialog, or clear search/selection after success.
        self.terminal.write_all(b"\x1b")?;
        thread::sleep(Duration::from_millis(100));
        self.pump()?;
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.terminal.write_all(b"\x11")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            self.pump()?;
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "Shell failed: {status}");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        bail!("MDIR did not exit");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn shell_cd_updates_browser_and_parent_shell() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "mdir-shell-regression-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("home"))?;
        fs::create_dir(root.join("space 한글"))?;
        let cases = [
            (vec!["cd /"], PathBuf::from("/")),
            (vec!["cd .."], root.parent().unwrap().to_path_buf()),
            (vec!["cd \"space 한글\""], root.join("space 한글")),
            (vec!["cd"], root.join("home")),
            (vec!["cd -"], root.join("home")),
            (vec!["cd /", "cd -"], root.clone()),
            (vec!["cd /does-not-exist-mdir-regression"], root.clone()),
            (vec!["cd /; false"], PathBuf::from("/")),
            (vec!["(cd /)"], root.clone()),
        ];
        for shell in ["/bin/bash", "/bin/zsh", "/bin/sh"] {
            for (commands, expected) in &cases {
                let marker = root.join("parent-cwd");
                for output in [&marker, &root.join("home/command-cwd")] {
                    if output.exists() {
                        fs::remove_file(output)?;
                    }
                }
                let mut session = Session::launch(shell, &root, &marker)?;
                for command in commands {
                    session.shell_command(command)?;
                }
                if commands.last().is_some_and(|command| {
                    command.contains("does-not-exist") || command.ends_with("false")
                }) {
                    ensure!(
                        session
                            .output
                            .windows(b"Operation failed".len())
                            .any(|chunk| chunk == b"Operation failed"),
                        "Failed command must report its error"
                    );
                }
                // Independent ground truth: ask the next shell command for its actual cwd.
                session.shell_command("pwd -P > \"$HOME/command-cwd\"")?;
                session.finish()?;
                eprintln!(
                    "Reading {} and {}",
                    marker.display(),
                    root.join("home/command-cwd").display()
                );
                let mut expected_bytes = expected.as_os_str().as_encoded_bytes().to_vec();
                expected_bytes.push(b'\n');
                let description = format!("{shell}: {commands:?}");
                ensure!(
                    fs::read(&marker)? == expected_bytes,
                    "Parent shell cwd mismatch: {description}"
                );
                ensure!(
                    fs::read(root.join("home/command-cwd"))? == expected_bytes,
                    "Command cwd mismatch: {description}"
                );
                eprintln!("PASS {description}");
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(&root).context("Clean up regression fixtures")?;
    result
}

#[test]
fn deletion_confirms_current_or_marked_files_and_preserves_cancelled_files() -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "mdir-delete-regression-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("home"))?;
        let keys: &[(&str, &[u8])] = &[
            ("Delete", b"\x1b[3~"),
            ("F8", b"\x1b[19~"),
            ("Alt+D", b"\x1bd"),
        ];
        // Cancellation controls verify that reaching the dialog alone cannot delete files.
        let confirmations: &[(&str, &[u8])] = &[
            ("Yes", b"y\r"),
            ("default Cancel", b"\r"),
            ("Esc after Yes", b"y\x1b"),
        ];
        for (key_name, key) in keys {
            for marked in [false, true] {
                for (choice, confirmation) in confirmations {
                    for name in ["alpha.txt", "bravo.txt", "keep.txt"] {
                        fs::write(root.join(name), name)?;
                    }
                    let marker = root.join("parent-cwd");
                    let mut session = Session::launch("/bin/bash", &root, &marker)?;
                    session.terminal.write_all(b"alpha")?;
                    if marked {
                        session.terminal.write_all(b"  ")?;
                    }
                    let start = session.output.len();
                    session.terminal.write_all(key)?;
                    session.wait_for(start, b"Permanently delete ")?;
                    ensure!(
                        root.join("alpha.txt").exists() && root.join("bravo.txt").exists(),
                        "Dialog must not delete before confirmation"
                    );
                    let start = session.output.len();
                    session.terminal.write_all(confirmation)?;
                    session.wait_for(
                        start,
                        if *choice == "Yes" {
                            b"Deleted"
                        } else {
                            b"cancelled"
                        },
                    )?;
                    session.finish()?;
                    let delete = *choice == "Yes";
                    eprintln!("Checking {} alpha.txt, bravo.txt, keep.txt", root.display());
                    ensure!(
                        root.join("alpha.txt").exists() != delete,
                        "Current/marked file: {key_name}, marked={marked}, {choice}"
                    );
                    ensure!(
                        root.join("bravo.txt").exists() != (delete && marked),
                        "Second file: {key_name}, marked={marked}, {choice}"
                    );
                    ensure!(
                        fs::read(root.join("keep.txt"))? == b"keep.txt",
                        "Unselected file must survive"
                    );
                    if !delete {
                        ensure!(
                            fs::read(root.join("alpha.txt"))? == b"alpha.txt",
                            "Cancel must preserve file contents"
                        );
                    }
                    eprintln!("PASS {key_name}, marked={marked}, {choice}");
                }
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(&root).context("Clean up deletion fixtures")?;
    result
}
