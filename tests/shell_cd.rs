//! Drives the real binary through a PTY; checks shell cwd and file deletion against the filesystem.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeSet,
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
        let search_path =
            std::env::var_os("PATH").context("PATH must be set for the shell wrapper")?;
        Self::launch_with_path(shell, root, marker, &search_path)
    }

    fn launch_with_path(
        shell: &str,
        root: &Path,
        marker: &Path,
        search_path: &std::ffi::OsStr,
    ) -> Result<Self> {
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
            .env("XDG_DATA_HOME", root.join("xdg-data"))
            .env("PATH", search_path)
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
            ("Shift+Delete", b"\x1b[3;2~"),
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
                    let before = trash_infos(&root)?;
                    let permanent = *key_name == "Shift+Delete";
                    let marker = root.join("parent-cwd");
                    let mut session = Session::launch("/bin/bash", &root, &marker)?;
                    session.terminal.write_all(b"alpha")?;
                    if marked {
                        session.terminal.write_all(b"  ")?;
                    }
                    let start = session.output.len();
                    session.terminal.write_all(key)?;
                    session.wait_for(
                        start,
                        if permanent {
                            b"Permanently delete"
                        } else {
                            b"trash:"
                        },
                    )?;
                    ensure!(
                        root.join("alpha.txt").exists() && root.join("bravo.txt").exists(),
                        "Dialog must not delete before confirmation"
                    );
                    let start = session.output.len();
                    session.terminal.write_all(confirmation)?;
                    session.wait_for(
                        start,
                        if *choice == "Yes" {
                            if permanent { b"Deleted" } else { b"Trashed" }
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
                    let after = trash_infos(&root)?;
                    let added: Vec<_> = after.difference(&before).collect();
                    let expected_trashed = if delete && !permanent {
                        if marked { 2 } else { 1 }
                    } else {
                        0
                    };
                    ensure!(
                        added.len() == expected_trashed,
                        "Wrong number of trash entries: {key_name}, {choice}"
                    );
                    for info in added {
                        eprintln!("Reading trash metadata {}", info.display());
                        let metadata = fs::read_to_string(info)?;
                        let name = info
                            .file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .strip_suffix(".trashinfo")
                            .unwrap();
                        let payload = root.join("xdg-data/Trash/files").join(name);
                        eprintln!("Reading trashed payload {}", payload.display());
                        let bytes = fs::read(payload)?;
                        ensure!(
                            bytes == b"alpha.txt" || (marked && bytes == b"bravo.txt"),
                            "Trash payload mismatch"
                        );
                        let original = root.join(std::str::from_utf8(&bytes)?);
                        ensure!(
                            metadata
                                .lines()
                                .any(|line| line == format!("Path={}", original.display())),
                            "Trash metadata must retain original path"
                        );
                        ensure!(
                            metadata
                                .lines()
                                .any(|line| line.starts_with("DeletionDate=")),
                            "Trash metadata missing deletion date"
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

fn trash_infos(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let info = root.join("xdg-data/Trash/info");
    if !info.try_exists()? {
        return Ok(BTreeSet::new());
    }
    fs::read_dir(info)?.map(|entry| Ok(entry?.path())).collect()
}

#[test]
fn gio_failure_never_falls_back_to_permanent_deletion() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = std::env::temp_dir().join(format!(
        "mdir-gio-failure-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("home"))?;
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        // Keep wrapper utilities available while excluding GIO from PATH.
        symlink("/usr/bin/mktemp", bin.join("mktemp"))?;
        symlink("/usr/bin/rm", bin.join("rm"))?;
        for failure in ["missing", "nonzero exit"] {
            if failure == "nonzero exit" {
                let gio = bin.join("gio");
                fs::write(
                    &gio,
                    "#!/bin/sh\nprintf 'injected trash failure\\n' >&2\nexit 1\n",
                )?;
                fs::set_permissions(gio, fs::Permissions::from_mode(0o700))?;
            }
            fs::write(root.join("alpha.txt"), b"alpha payload")?;
            fs::write(root.join("bravo.txt"), b"bravo payload")?;
            let mut session = Session::launch_with_path(
                "/bin/bash",
                &root,
                &root.join("parent-cwd"),
                bin.as_os_str(),
            )?;
            session.terminal.write_all(b"alpha  ")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b[3~")?;
            session.wait_for(start, b"trash:")?;
            let start = session.output.len();
            session.terminal.write_all(b"y\r")?;
            session.wait_for(start, b"[MDIR-3]")?;
            session.terminal.write_all(b"\x1b")?;
            thread::sleep(Duration::from_millis(100));
            session.finish()?;
            eprintln!(
                "Reading preserved files after gio {failure}: {}",
                root.display()
            );
            ensure!(
                fs::read(root.join("alpha.txt"))? == b"alpha payload",
                "GIO failure removed source"
            );
            ensure!(
                fs::read(root.join("bravo.txt"))? == b"bravo payload",
                "GIO failure removed another marked file"
            );
            ensure!(
                trash_infos(&root)?.is_empty(),
                "Failure must not report successful trashing"
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn gio_preserves_directory_payload_and_trashes_symlink_without_following_it() -> Result<()> {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(format!(
        "mdir-gio-tree-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("home"))?;
        fs::create_dir_all(root.join("alpha-dir/nested"))?;
        fs::write(root.join("alpha-dir/nested/payload"), b"directory payload")?;
        fs::create_dir(root.join("keep-dir"))?;
        fs::write(root.join("keep-dir/safe"), b"untouched target")?;
        symlink(root.join("keep-dir"), root.join("bravo-link"))?;
        let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
        session.terminal.write_all(b"alpha  ")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[3~")?;
        session.wait_for(start, b"trash:")?;
        let start = session.output.len();
        session.terminal.write_all(b"y\r")?;
        session.wait_for(start, b"Trashed")?;
        session.finish()?;
        eprintln!(
            "Reading directory payload, symlink, and preserved target in {}",
            root.display()
        );
        ensure!(
            !root.join("alpha-dir").try_exists()?,
            "Directory source still present"
        );
        ensure!(
            root.join("bravo-link").symlink_metadata().is_err(),
            "Symlink source still present"
        );
        ensure!(
            fs::read(root.join("xdg-data/Trash/files/alpha-dir/nested/payload"))?
                == b"directory payload",
            "Directory payload lost"
        );
        ensure!(
            fs::read_link(root.join("xdg-data/Trash/files/bravo-link"))? == root.join("keep-dir"),
            "Trash did not preserve symlink"
        );
        ensure!(
            fs::read(root.join("keep-dir/safe"))? == b"untouched target",
            "Symlink target was modified"
        );
        ensure!(trash_infos(&root)?.len() == 2, "Missing restore metadata");
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn copy_move_destinations_support_typing_nested_tree_and_cancellation() -> Result<()> {
    let fixture = std::env::temp_dir().join(format!(
        "mdir-destination-regression-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let operations: &[(&str, &[u8])] = &[("copy", b"\x1bc"), ("move", b"\x1bm")];
        let mut case_index = 0;
        for (operation, shortcut) in operations {
            for marked in [false, true] {
                for mode in ["typed", "tree", "cancel tree", "edit chosen", "cancel both"] {
                    if marked && mode == "edit chosen" {
                        continue;
                    }
                    case_index += 1;
                    let root = fixture.join(format!("case-{case_index}"));
                    fs::create_dir(&root)?;
                    fs::create_dir(root.join("home"))?;
                    let destination = root.join("destination space 한글");
                    let nested = destination.join("nested");
                    fs::create_dir_all(&nested)?;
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
                    session.terminal.write_all(shortcut)?;
                    session.wait_for(start, b"browse")?;
                    session.terminal.write_all(b"\x15")?;
                    let initial = match mode {
                        "tree" | "edit chosen" => destination.join("missing/new-file"),
                        "cancel tree" if !marked => destination.join("cancel-kept.txt"),
                        _ => destination.clone(),
                    };
                    session
                        .terminal
                        .write_all(initial.to_str().unwrap().as_bytes())?;
                    let final_destination = if mode == "typed" {
                        destination.clone()
                    } else {
                        let start = session.output.len();
                        session.terminal.write_all(b"\x1b[21~")?;
                        session.wait_for(start, b"destination")?;
                        // The tree must start at the typed path's nearest existing directory.
                        // That directory is already expanded; Right selects its nested child.
                        session.terminal.write_all(b"\x1b[C")?;
                        let start = session.output.len();
                        session.terminal.write_all(
                            if mode == "cancel tree" || mode == "cancel both" {
                                b"\x1b"
                            } else {
                                b"\r"
                            },
                        )?;
                        session.wait_for(start, b"browse")?;
                        if mode == "cancel tree" && !marked {
                            destination.join("cancel-kept.txt")
                        } else if mode == "cancel tree" || mode == "cancel both" {
                            destination.clone()
                        } else if mode == "edit chosen" {
                            session.terminal.write_all(b"renamed.txt")?;
                            nested.join("renamed.txt")
                        } else {
                            nested.clone()
                        }
                    };
                    // Neither choosing a tree node nor cancelling that chooser may run the operation.
                    ensure!(
                        fs::read(root.join("alpha.txt"))? == b"alpha.txt",
                        "Source changed before final Enter"
                    );
                    ensure!(
                        fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                        "Marked source changed before final Enter"
                    );
                    ensure!(
                        fs::read_dir(&nested)?.next().is_none(),
                        "Tree selection performed the operation prematurely"
                    );
                    let start = session.output.len();
                    if mode == "cancel both" {
                        session.terminal.write_all(b"\x1b")?;
                        thread::sleep(Duration::from_millis(100));
                        session.pump()?;
                    } else {
                        session.terminal.write_all(b"\r")?;
                        session.wait_for(start, b"Done")?;
                    }
                    session.finish()?;
                    eprintln!(
                        "Checking {operation}, marked={marked}, {mode}: {}",
                        root.display()
                    );
                    ensure!(
                        fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
                        "Destination picker changed source/shell cwd"
                    );
                    ensure!(
                        fs::read(root.join("keep.txt"))? == b"keep.txt",
                        "Unselected file modified"
                    );
                    if mode == "cancel both" {
                        ensure!(
                            fs::read(root.join("alpha.txt"))? == b"alpha.txt",
                            "Cancelled operation removed source"
                        );
                        ensure!(
                            fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                            "Cancelled operation changed another source"
                        );
                        ensure!(
                            fs::read_dir(&destination)?.count() == 1,
                            "Cancelled operation wrote destination"
                        );
                        continue;
                    }
                    let single_target =
                        matches!(mode, "edit chosen") || (mode == "cancel tree" && !marked);
                    let target_alpha = if single_target {
                        final_destination.clone()
                    } else {
                        final_destination.join("alpha.txt")
                    };
                    ensure!(
                        fs::read(&target_alpha)? == b"alpha.txt",
                        "Wrong destination or payload: {operation}, {mode}"
                    );
                    ensure!(
                        root.join("alpha.txt").try_exists()? == (*operation == "copy"),
                        "Wrong source handling: {operation}"
                    );
                    if marked {
                        ensure!(
                            fs::read(final_destination.join("bravo.txt"))? == b"bravo.txt",
                            "Marked set lost while choosing destination"
                        );
                        ensure!(
                            root.join("bravo.txt").try_exists()? == (*operation == "copy"),
                            "Wrong marked source handling"
                        );
                    } else {
                        ensure!(
                            fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                            "Unmarked source modified"
                        );
                    }
                }
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}
