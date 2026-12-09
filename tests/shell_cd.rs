//! Drives the real binary through a PTY; checks shell cwd and file deletion against the filesystem.
use anyhow::{Context, Result, bail, ensure};
#[path = "support/file_colors.rs"]
mod file_color_cases;
#[path = "support/recursive_find.rs"]
mod recursive_find_cases;
use std::{
    collections::{BTreeSet, VecDeque},
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::{fd::FromRawFd, unix::ffi::OsStringExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Session {
    child: Child,
    terminal: File,
    output: Vec<u8>,
    screen: vt100::Parser,
    frames: VecDeque<(usize, String)>,
}

fn test_temp_dir() -> Result<PathBuf> {
    let binary = std::env::var_os("VIMDIR_TEST_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_vimdir")));
    let output = Command::new(binary).arg("--print-temp-dir").output()?;
    ensure!(
        output.status.success(),
        "Temporary directory setup failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = output
        .stdout
        .strip_suffix(b"\n")
        .context("Temporary directory path has no terminator")?;
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()));
    eprintln!("Using private temporary directory {}", path.display());
    Ok(path)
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
        Self::launch_with_env(shell, root, marker, search_path, &[])
    }

    fn launch_with_env(
        shell: &str,
        root: &Path,
        marker: &Path,
        search_path: &std::ffi::OsStr,
        environment: &[(&str, &std::ffi::OsStr)],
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
        let binary = std::env::var_os("VIMDIR_TEST_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_vimdir")));
        let wrapper = Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/vimdir.sh");
        let child = Command::new(shell)
            .arg("-c")
            .arg(
                r#". "$1"
export VIMDIR_BIN="$2"
export OLDPWD="$3/home"
if [ "${VIMDIR_TEST_START_IN_SHELL-}" = yes ]; then
    builtin cd -- "$3" || exit
    vimdir
else
    vimdir "$3"
fi
vimdir_result=$?
command pwd -P > "$4"
if [ -n "${VIMDIR_TEST_LOGICAL_MARKER-}" ]; then
    command pwd -L > "$VIMDIR_TEST_LOGICAL_MARKER"
fi
exit "$vimdir_result""#,
            )
            .arg("vimdir-regression")
            .arg(wrapper)
            .arg(binary)
            .arg(root)
            .arg(marker)
            .env_remove("PAGER")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_STATE_HOME")
            .envs(environment.iter().copied())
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
            screen: vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0),
            frames: VecDeque::new(),
        };
        session.wait_for(0, b"F12Menu")?;
        Ok(session)
    }

    fn pump(&mut self) -> Result<()> {
        let mut buffer = [0; 8192];
        loop {
            match self.terminal.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    self.output.extend_from_slice(&buffer[..count]);
                    self.screen.process(&buffer[..count]);
                    self.frames
                        .push_back((self.output.len(), self.screen.screen().contents()));
                    if self.frames.len() > 256 {
                        self.frames.pop_front();
                    }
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
                || self.frames.iter().any(|(position, text)| {
                    *position > start && text.contains(std::str::from_utf8(expected).unwrap())
                })
            {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        bail!(
            "PTY missing {:?}: {}",
            String::from_utf8_lossy(expected),
            self.screen.screen().contents()
        );
    }

    fn shell_command(&mut self, text: &str) -> Result<()> {
        self.terminal.write_all(b"!")?;
        let start = self.output.len();
        self.terminal.write_all(text.as_bytes())?;
        self.terminal.write_all(b"\r")?;
        self.wait_for(start, b"Press Enter to return")?;
        let start = self.output.len();
        self.terminal.write_all(b"\r")?;
        // Entering the alternate screen briefly restores the old footer. Only
        // accept frames after the subsequent clear and fresh application draw.
        self.wait_for(start, b"\x1b[2J")?;
        let cleared = start
            + self.output[start..]
                .windows(4)
                .rposition(|bytes| bytes == b"\x1b[2J")
                .context("Missing terminal clear")?
            + 4;
        self.wait_for(cleared, b"F12Menu")?;
        // The footer is drawn while an asynchronous navigation is still pending.
        // Wait for completion before Esc, which intentionally cancels pending reads.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.pump()?;
            let screen = self.screen.screen().contents();
            if !screen.contains("reading directory") && !screen.contains("reading dir ") {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "Directory read did not finish after shell command"
            );
            thread::sleep(Duration::from_millis(10));
        }
        // Close an expected error dialog. Successful commands preserve marks;
        // sending Esc in Normal mode would clear them before the next command.
        if self.screen.screen().contents().contains("[VIEW]") {
            let start = self.output.len();
            self.terminal.write_all(b"\x1b")?;
            self.wait_for(start, b"[NORMAL]")?;
        }
        Ok(())
    }

    fn rename_current(&mut self, name: &str) -> Result<()> {
        let start = self.output.len();
        self.terminal.write_all(b"r")?;
        self.wait_for(start, b"[INPUT]")?;
        let start = self.output.len();
        self.terminal.write_all(b"\x15")?;
        self.terminal.write_all(name.as_bytes())?;
        self.terminal.write_all(b"\r")?;
        self.wait_for(start, b"[NORMAL]")
    }

    fn wait_remote_complete(&mut self, start: usize) -> Result<()> {
        self.wait_active_status(start, "Remote operation complete")
    }

    fn colors_for(&self, needle: &str) -> Result<(vt100::Color, vt100::Color)> {
        for (row, line) in self.screen.screen().contents().lines().enumerate() {
            if let Some(index) = line.find(needle) {
                // These assertions use ASCII UI labels; borders occupy one cell.
                let column = line[..index].chars().count();
                let cell = self
                    .screen
                    .screen()
                    .cell(row as u16, column as u16)
                    .context("UI label outside terminal bounds")?;
                return Ok((cell.fgcolor(), cell.bgcolor()));
            }
        }
        bail!("UI label not visible: {needle}")
    }

    fn wait_active_status(&mut self, start: usize, expected: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.pump()?;
            let text = self.screen.screen().contents();
            if self.output.len() > start
                && text
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains("[NORMAL]"))
                && text
                    .lines()
                    .rev()
                    .nth(1)
                    .is_some_and(|line| line.contains(expected))
            {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "Remote operation did not complete: {}",
                self.screen.screen().contents()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish(&mut self) -> Result<()> {
        self.terminal.write_all(b"\x11")?;
        self.wait_exit()
    }

    fn wait_exit(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            self.pump()?;
            if let Some(status) = self.child.try_wait()? {
                ensure!(status.success(), "Shell failed: {status}");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        bail!("vimdir did not exit");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn local_browser_tab_does_not_open_files_or_enter_directories() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = test_temp_dir()?.join(format!(
        "vd-local-tab-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing local Tab fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("folder"))?;
        fs::write(root.join("file.txt"), b"cursor payload")?;
        fs::write(root.join("untouched.txt"), b"negative control")?;
        let pager = root.join("pager");
        fs::write(
            &pager,
            "#!/bin/sh\nprintf called > pager-called\nprintf 'PAGER_CALLED\\n'\nIFS= read -r response\n",
        )?;
        fs::set_permissions(&pager, fs::Permissions::from_mode(0o700))?;
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let marker = root.join("cwd");
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &marker,
            &path,
            &[("PAGER", pager.as_os_str())],
        )?;
        let start = session.output.len();
        session.terminal.write_all(b"/file.txt\r\t")?;
        session.wait_for(start, b"Search accepted")?;
        session.rename_current("renamed.txt")?;
        ensure!(
            !root.join("pager-called").exists(),
            "Tab launched the viewer"
        );
        let start = session.output.len();
        session
            .terminal
            .write_all(b"/folder\r\t:mkdir stayed-local\r")?;
        session.wait_for(start, b"Created directory:")?;
        ensure!(
            root.join("stayed-local").is_dir() && !root.join("folder/stayed-local").exists(),
            "Tab entered a folder"
        );
        let start = session.output.len();
        session.terminal.write_all(b"/folder\r\r")?;
        session.wait_for(
            start,
            format!("Path {}", root.join("folder").display()).as_bytes(),
        )?;
        let start = session.output.len();
        session.terminal.write_all(b":mkdir entered-with-enter\r")?;
        session.wait_for(start, b"Created directory:")?;
        session.terminal.write_all(b"q")?;
        session.wait_exit()?;
        eprintln!("Reading local Tab ground truth in {}", root.display());
        ensure!(
            root.join("folder/entered-with-enter").is_dir(),
            "Enter no longer enters directories"
        );
        ensure!(
            fs::read(root.join("renamed.txt"))? == b"cursor payload"
                && fs::read(root.join("untouched.txt"))? == b"negative control",
            "Tab changed cursor/files"
        );
        ensure!(
            fs::read(&marker)? == format!("{}\n", root.join("folder").display()).as_bytes(),
            "Local q no longer exits to shell cwd"
        );
        Ok(())
    })();
    eprintln!("Removing local Tab fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn ctrl_z_restores_the_terminal_and_fg_preserves_dialog_marks_and_shell_handoff() -> Result<()> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let fixture = test_temp_dir()?.join(format!(
        "vd-suspend-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing suspend/resume fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for shell in ["/bin/bash", "/bin/zsh"] {
            let root = fixture.join(Path::new(shell).file_name().unwrap());
            let child = root.join("child");
            fs::create_dir_all(&child)?;
            fs::write(child.join("alpha.txt"), b"marked source")?;
            fs::write(child.join("bravo.txt"), b"cursor source")?;
            let final_cwd = root.join("final-cwd");
            let (mut master, mut slave) = (-1, -1);
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 100,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            ensure!(
                unsafe {
                    libc::openpty(
                        &mut master,
                        &mut slave,
                        std::ptr::null_mut(),
                        std::ptr::null(),
                        &size,
                    )
                } == 0,
                "openpty: {}",
                std::io::Error::last_os_error()
            );
            // Each descriptor is owned by exactly one File.
            let terminal = unsafe { File::from_raw_fd(master) };
            let input = unsafe { File::from_raw_fd(slave) };
            let flags = unsafe { libc::fcntl(master, libc::F_GETFL) };
            ensure!(
                flags >= 0
                    && unsafe { libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
                "Cannot configure PTY master"
            );
            let binary = std::env::var_os("VIMDIR_TEST_BIN")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_vimdir")));
            let mut command = Command::new(shell);
            if shell.ends_with("bash") {
                command.args(["--noprofile", "--norc", "-i"]);
            } else {
                command.args(["-f", "-i"]);
            }
            command
                .current_dir(&root)
                .env("PS1", "JOB_READY> ")
                .env("PROMPT", "JOB_READY> ")
                .env("TERM", "xterm-256color")
                .env("HOME", root.join("home"))
                .env("VIMDIR_BIN", binary)
                .env(
                    "JOB_WRAPPER",
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("shell/vimdir.sh"),
                )
                .env("JOB_ROOT", &root)
                .env("JOB_FINAL_CWD", &final_cwd)
                .env("XDG_CONFIG_HOME", root.join("config"))
                .stdin(Stdio::from(input.try_clone()?))
                .stdout(Stdio::from(input.try_clone()?))
                .stderr(Stdio::from(input));
            // A controlling terminal and a real interactive shell are essential:
            // orphaned/noninteractive process groups can ignore SIGTSTP.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut session = Session {
                child: command.spawn()?,
                terminal,
                output: Vec::new(),
                screen: vt100::Parser::new(24.try_into().unwrap(), 100.try_into().unwrap(), 0),
                frames: VecDeque::new(),
            };
            session.wait_for(0, b"JOB_READY> ")?;
            let mut shell_attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
            ensure!(
                unsafe {
                    libc::tcgetattr(session.terminal.as_raw_fd(), shell_attributes.as_mut_ptr())
                } == 0,
                "Cannot read initial shell terminal attributes"
            );
            let shell_attributes = unsafe { shell_attributes.assume_init() };
            let start = session.output.len();
            session
                .terminal
                .write_all(br#"if [ -n "${BASH_VERSION-}" ]; then PROMPT_COMMAND=('export JOB_PROMPT_PRESERVED=yes'); else existing_prompt() { export JOB_PROMPT_PRESERVED=yes; }; precmd_functions=(existing_prompt); fi
. "$JOB_WRAPPER"; vimdir "$JOB_ROOT"
"#)?;
            session.wait_for(start, b"F12Menu")?;
            let start = session.output.len();
            session.terminal.write_all(b"/child\r\r")?;
            session.wait_for(start, format!("Path {}", child.display()).as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"/alpha\r /bravo\r")?;
            session.wait_for(start, b"1 marked")?;
            for mode in ["normal", "compression"] {
                if mode == "compression" {
                    let start = session.output.len();
                    session.terminal.write_all(b"C\t\x15archive preserved")?;
                    session.wait_for(start, b"archive preserved.tar.zst")?;
                }
                let foreground = unsafe { libc::tcgetpgrp(session.terminal.as_raw_fd()) };
                ensure!(
                    foreground > 0 && foreground != session.child.id() as i32,
                    "Negative control: vimdir is not a separate foreground job"
                );
                let start = session.output.len();
                session.terminal.write_all(b"\x1a")?;
                session.wait_for(start, b"JOB_READY> ")?;
                // Leaving the alternate screen can reveal an old shell prompt
                // before SIGTSTP has stopped the job and the shell reclaims it.
                let deadline = Instant::now() + Duration::from_secs(5);
                while unsafe { libc::tcgetpgrp(session.terminal.as_raw_fd()) }
                    != session.child.id() as i32
                {
                    ensure!(Instant::now() < deadline, "Shell did not reclaim terminal");
                    session.pump()?;
                    thread::sleep(Duration::from_millis(10));
                }
                session.pump()?;
                ensure!(
                    !session.screen.screen().alternate_screen()
                        && !session.screen.screen().hide_cursor(),
                    "Suspension left the shell on the alternate screen or hid its cursor"
                );
                ensure!(
                    unsafe { libc::tcgetpgrp(session.terminal.as_raw_fd()) }
                        == session.child.id() as i32,
                    "Shell did not reclaim terminal"
                );
                let status_path = PathBuf::from(format!("/proc/{foreground}/status"));
                eprintln!("Reading stopped job state {}", status_path.display());
                let status = fs::read_to_string(&status_path)?;
                ensure!(
                    status
                        .lines()
                        .any(|line| line.starts_with("State:") && line.contains("T (stopped)")),
                    "Job did not actually stop: {status}"
                );
                let mut attributes = std::mem::MaybeUninit::<libc::termios>::uninit();
                ensure!(
                    unsafe {
                        libc::tcgetattr(session.terminal.as_raw_fd(), attributes.as_mut_ptr())
                    } == 0,
                    "Cannot read terminal attributes"
                );
                let attributes = unsafe { attributes.assume_init() };
                // Interactive line editors use their own noncanonical settings.
                // Compare with this shell's actual prompt, not stty sane defaults.
                ensure!(
                    attributes.c_lflag == shell_attributes.c_lflag
                        && attributes.c_iflag == shell_attributes.c_iflag
                        && attributes.c_oflag == shell_attributes.c_oflag,
                    "Shell terminal settings changed after suspension"
                );
                let start = session.output.len();
                session
                    .terminal
                    .write_all(b"unset JOB_PROMPT_PRESERVED; fg\n")?;
                session.wait_for(
                    start,
                    if mode == "normal" {
                        b"[NORMAL]"
                    } else {
                        b"[COMPRESS]"
                    },
                )?;
                session.wait_for(start, b"1 marked")?;
                if mode == "compression" {
                    session.wait_for(start, b"archive preserved.tar.zst")?;
                    let start = session.output.len();
                    session.terminal.write_all(b"\x1b")?;
                    session.wait_for(start, b"Compression cancelled")?;
                }
            }
            session.rename_current("renamed.txt")?;
            let start = session.output.len();
            session.terminal.write_all(b"q")?;
            session.wait_for(start, b"JOB_READY> ")?;
            let start = session.output.len();
            session
                .terminal
                .write_all(b"pwd -L > \"$JOB_FINAL_CWD\"; printf 'HOOK_%s\\n' \"$JOB_PROMPT_PRESERVED\"; printf 'VIMDIR_%s\\n' RETURNED\n")?;
            session.wait_for(start, b"VIMDIR_RETURNED")?;
            session.wait_for(start, b"HOOK_yes")?;
            eprintln!(
                "Reading final shell cwd {} and preserved files in {}",
                final_cwd.display(),
                child.display()
            );
            ensure!(
                fs::read(&final_cwd)? == format!("{}\n", child.display()).as_bytes(),
                "Suspension lost shell cwd handoff"
            );
            ensure!(
                fs::read(child.join("renamed.txt"))? == b"cursor source"
                    && fs::read(child.join("alpha.txt"))? == b"marked source",
                "Suspension changed cursor or files"
            );
            ensure!(
                !child.join("archive preserved.tar.zst").exists(),
                "Suspension started compression"
            );
            session.terminal.write_all(b"exit\n")?;
            session.wait_exit()?;
        }
        Ok(())
    })();
    eprintln!("Removing suspend/resume fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn shell_cd_updates_browser_and_parent_shell() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vimdir-shell-regression-{}-{}",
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
            (vec!["cd /does-not-exist-vimdir-regression"], root.clone()),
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
                            .frames
                            .iter()
                            .any(|(_, frame)| frame.contains("Operation failed")),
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
                let parent_cwd = fs::read(&marker)?;
                ensure!(
                    parent_cwd == expected_bytes,
                    "Parent shell cwd mismatch: {description}; actual {:?}, expected {:?}; last screen {}",
                    String::from_utf8_lossy(&parent_cwd),
                    String::from_utf8_lossy(&expected_bytes),
                    session.screen.screen().contents()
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
    let root = test_temp_dir()?.join(format!(
        "vimdir-delete-regression-{}-{}",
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
            ("d", b"d"),
            ("D", b"D"),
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
                    let permanent = matches!(*key_name, "Shift+Delete" | "D");
                    let marker = root.join("parent-cwd");
                    let mut session = Session::launch("/bin/bash", &root, &marker)?;
                    session.terminal.write_all(b"/alpha\r")?;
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

#[test]
fn yes_no_dialog_h_l_toggle_like_arrows_without_intercepting_filename_input() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vd-confirm-h-l-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing confirmation key fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let choices: &[(&[u8], bool)] = &[
            (b"h\r", true),
            (b"l\r", true),
            (b"hh\r", false),
            (b"ll\r", false),
            (b"hl\r", false),
            (b"yh\r", false),
            (b"yl\r", false),
        ];
        for (index, (keys, delete)) in choices.iter().enumerate() {
            let root = fixture.join(format!("case-{index}"));
            let source = root.join("alpha.txt");
            let keep = root.join("keep.txt");
            eprintln!("Writing fixtures {}, {}", source.display(), keep.display());
            fs::create_dir_all(root.join("home"))?;
            fs::write(&source, b"selected payload")?;
            fs::write(&keep, b"unselected control")?;
            let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
            let start = session.output.len();
            session.terminal.write_all(b"/alpha\rD")?;
            session.wait_for(start, b"Permanently delete")?;
            eprintln!("Reading source before confirmation {}", source.display());
            ensure!(
                fs::read(&source)? == b"selected payload",
                "Deleted before Enter"
            );
            let start = session.output.len();
            session.terminal.write_all(keys)?;
            session.wait_for(start, if *delete { b"Deleted" } else { b"cancelled" })?;
            session.finish()?;
            eprintln!(
                "Reading confirmation results {}, {}",
                source.display(),
                keep.display()
            );
            ensure!(
                source.try_exists()? != *delete,
                "Wrong h/l choice: {keys:?}"
            );
            ensure!(
                fs::read(&keep)? == b"unselected control",
                "Unselected file changed"
            );
            if !delete {
                ensure!(
                    fs::read(&source)? == b"selected payload",
                    "Cancel changed source"
                );
            }
        }
        let root = fixture.join("text-input");
        fs::create_dir_all(root.join("home"))?;
        let source = root.join("alpha.txt");
        let target = root.join("hall.txt");
        eprintln!("Writing text input fixture {}", source.display());
        fs::write(&source, b"filename input control")?;
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
        session.terminal.write_all(b"/alpha\r")?;
        session.rename_current("hall.txt")?;
        session.finish()?;
        eprintln!("Reading text input result {}", target.display());
        ensure!(
            fs::read(&target)? == b"filename input control",
            "h/l were not typed literally"
        );
        ensure!(!source.try_exists()?, "Rename did not run");
        Ok(())
    })();
    eprintln!("Removing confirmation key fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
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
    let root = test_temp_dir()?.join(format!(
        "vimdir-gio-failure-{}-{}",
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
            session.terminal.write_all(b"/alpha\r  ")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b[3~")?;
            session.wait_for(start, b"trash:")?;
            let start = session.output.len();
            session.terminal.write_all(b"y\r")?;
            session.wait_for(start, b"[VIMDIR-3]")?;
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
    let root = test_temp_dir()?.join(format!(
        "vimdir-gio-tree-{}-{}",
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
        session.terminal.write_all(b"/alpha\r  ")?;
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
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-destination-regression-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let operations: &[(&str, &[u8])] = &[
            ("copy", b"c"),
            ("move", b"M"),
            ("copy", b"\x1bc"),
            ("move", b"\x1bm"),
        ];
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
                    session.terminal.write_all(b"/alpha\r")?;
                    if marked {
                        session.terminal.write_all(b"  ")?;
                    }
                    let start = session.output.len();
                    session.terminal.write_all(shortcut)?;
                    session.wait_for(start, b"[INPUT]")?;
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
                        session.wait_for(start, b"[TREE]")?;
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
                        session.wait_for(start, b"[INPUT]")?;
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

#[test]
fn vim_motions_select_the_expected_entry() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-vim-motions-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        // PTY is 24 rows; browser has 17 file rows, so horizontal movement advances 17 entries.
        let cases: &[(&str, &[u8], usize)] = &[
            ("j", b"ggjj", 0),
            ("k", b"Gk", 58),
            ("l", b"ggjjl", 17),
            ("h", b"Gh", 42),
            ("gg", b"Gggjj", 0),
            ("G", b"G", 59),
            ("Ctrl+D", b"ggjj\x04", 8),
            ("Ctrl+U", b"G\x15", 51),
        ];
        for (index, (name, keys, expected)) in cases.iter().enumerate() {
            let root = fixture.join(format!("case-{index}"));
            fs::create_dir(&root)?;
            fs::create_dir(root.join("home"))?;
            for file_index in 0..60 {
                let name = format!("file-{file_index:03}");
                fs::write(root.join(&name), name)?;
            }
            let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
            session.terminal.write_all(keys)?;
            session.rename_current("motion-result")?;
            session.finish()?;
            eprintln!("Reading motion result for {name}: {}", root.display());
            ensure!(
                fs::read(root.join("motion-result"))? == format!("file-{expected:03}").as_bytes(),
                "Wrong entry for {name}"
            );
            ensure!(
                !root.join(format!("file-{expected:03}")).try_exists()?,
                "Motion did not select expected source"
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn search_is_explicit_incremental_and_separate_from_normal_actions() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-modal-search-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let cases: &[(&str, &[u8], &str)] = &[
            ("substring case folding", b"/NOTE\r", "alpha-note"),
            ("next match", b"/match\rn", "match-b"),
            ("previous match wraps", b"/match\rN", "match-b"),
            ("q is text in Search", b"/q\r", "q.txt"),
            ("d is text in Search", b"/d\r", "delta"),
            ("unknown normal letters do not search", b"/b\rz", "bravo"),
            ("dot shows hidden files", b"./hidden\r", ".hidden.txt"),
            ("cancel restores cursor", b"/bravo\r/alpha", "bravo"),
            (
                "unmatched query restores cursor",
                b"/bravo\r/no-such-match\r",
                "bravo",
            ),
        ];
        for (index, (name, keys, expected)) in cases.iter().enumerate() {
            let root = fixture.join(format!("case-{index}"));
            fs::create_dir(&root)?;
            fs::create_dir(root.join("home"))?;
            for name in [
                "alpha-note",
                "bravo",
                "bz",
                "delta",
                "match-a",
                "match-b",
                "q.txt",
                ".hidden.txt",
            ] {
                fs::write(root.join(name), name)?;
            }
            let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
            let start = session.output.len();
            session.terminal.write_all(keys)?;
            if *name == "cancel restores cursor" {
                session.wait_for(start, b"[SEARCH]")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"cancelled")?;
            }
            if *name == "unmatched query restores cursor" {
                session.wait_for(start, b"No match")?;
            }
            session.rename_current("search-result")?;
            session.finish()?;
            eprintln!("Reading search result for {name}: {}", root.display());
            ensure!(
                fs::read(root.join("search-result"))? == expected.as_bytes(),
                "Wrong search selection for {name}"
            );
            ensure!(
                trash_infos(&root)?.is_empty(),
                "Typing in Search caused trashing"
            );
            ensure!(
                !root.join(expected).try_exists()?,
                "Search did not select expected source"
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn colon_commands_and_history_change_the_parent_shell_directory() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-modal-commands-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let cases: &[(&str, &[u8], &str)] = &[
            ("q", b"q", ""),
            (":q", b":q\r", ""),
            ("F11 is unbound", b"\x1b[23~:q\r", ""),
            (
                "cd quoted path",
                b":cd \"child space\"\r:q\r",
                "child space",
            ),
            ("cd home", b":cd\r:q\r", "home"),
            ("H goes back", b":cd \"child space\"\rH:q\r", ""),
            (
                "L goes forward",
                b":cd \"child space\"\rHL:q\r",
                "child space",
            ),
            ("Backspace is parent", b":cd \"child space\"\r\x7f:q\r", ""),
            ("mkdir quoted path", b":mkdir \"new dir\"\r:q\r", ""),
            (
                "mkdir literal shell punctuation",
                b":mkdir dir; touch injected\r:q\r",
                "",
            ),
        ];
        for (index, (name, keys, expected)) in cases.iter().enumerate() {
            let root = fixture.join(format!("case-{index}"));
            fs::create_dir(&root)?;
            fs::create_dir(root.join("home"))?;
            fs::create_dir(root.join("child space"))?;
            let marker = root.join("parent-cwd");
            let mut session = Session::launch("/bin/bash", &root, &marker)?;
            session.terminal.write_all(keys)?;
            session.wait_exit()?;
            eprintln!("Reading command result for {name}: {}", marker.display());
            ensure!(
                fs::read(&marker)?
                    == format!(
                        "{}\n",
                        if expected.is_empty() {
                            root.clone()
                        } else {
                            root.join(expected)
                        }
                        .display()
                    )
                    .as_bytes(),
                "Wrong cwd for {name}"
            );
            if *name == "mkdir quoted path" {
                ensure!(
                    root.join("new dir").is_dir(),
                    ":mkdir did not create quoted path"
                );
            }
            if *name == "mkdir literal shell punctuation" {
                ensure!(
                    root.join("dir; touch injected").is_dir(),
                    ":mkdir must treat the path literally"
                );
                ensure!(
                    !root.join("injected").try_exists()?,
                    "Colon command executed shell syntax"
                );
            }
        }
        // Only the requested colon commands exist; unknown commands fail visibly.
        let root = fixture.join("unknown-command");
        fs::create_dir(&root)?;
        fs::create_dir(root.join("home"))?;
        let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
        let start = session.output.len();
        session.terminal.write_all(b":sort name\r")?;
        session.wait_for(start, b"Unknown vimdir command")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.terminal.write_all(b":q\r")?;
        session.wait_exit()?;
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn visual_escape_preserves_marks_and_normal_escape_clears_them() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-visual-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for variant in [
            "v ends range",
            "Esc ends range",
            "existing marks",
            "second Esc clears range",
            "cancel search preserves marks",
            "cancel search and normal",
        ] {
            let root = fixture.join(variant);
            fs::create_dir(&root)?;
            fs::create_dir(root.join("home"))?;
            for name in [
                "alpha.txt",
                "bravo.txt",
                "charlie.txt",
                "keep.txt",
                "untouched.txt",
            ] {
                fs::write(root.join(name), name)?;
            }
            let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
            let clears_marks = matches!(
                variant,
                "second Esc clears range" | "cancel search and normal"
            );
            if variant.starts_with("cancel search") {
                let start = session.output.len();
                session.terminal.write_all(b"/alpha\r /charlie")?;
                session.wait_for(start, b"[SEARCH]")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"cancelled")?;
                session.wait_for(start, b"1 marked")?;
                if clears_marks {
                    let start = session.output.len();
                    session.terminal.write_all(b"\x1b")?;
                    session.wait_for(start, b"marks cleared")?;
                    session.wait_for(start, b"0 marked")?;
                }
            } else {
                if matches!(variant, "existing marks" | "second Esc clears range") {
                    session.terminal.write_all(b"/keep\r ")?;
                }
                let start = session.output.len();
                session.terminal.write_all(b"/alpha\rvjjk")?;
                session.wait_for(start, b"[VISUAL]")?;
                let start = session.output.len();
                session.terminal.write_all(if variant == "v ends range" {
                    b"v"
                } else {
                    b"\x1b"
                })?;
                session.wait_for(start, b"[NORMAL]")?;
                if variant == "second Esc clears range" {
                    session.wait_for(start, b"3 marked")?;
                    let start = session.output.len();
                    session.terminal.write_all(b"\x1b")?;
                    session.wait_for(start, b"marks cleared")?;
                    session.wait_for(start, b"0 marked")?;
                }
            }
            let start = session.output.len();
            session.terminal.write_all(b"d")?;
            session.wait_for(start, b"trash:")?;
            let start = session.output.len();
            session.terminal.write_all(b"y\r")?;
            session.wait_for(start, b"Trashed")?;
            session.finish()?;
            eprintln!("Checking visual selection {variant}: {}", root.display());
            ensure!(
                root.join("alpha.txt").try_exists()? == clears_marks,
                "Alpha should only be trashed while marked"
            );
            ensure!(
                root.join("bravo.txt").try_exists()?
                    == (variant == "cancel search preserves marks"),
                "Bravo should be trashed as a marked entry or the unmarked cursor entry"
            );
            ensure!(
                fs::read(root.join("charlie.txt"))? == b"charlie.txt",
                "Shrinking range retained an extra entry"
            );
            ensure!(
                root.join("keep.txt").try_exists()? != (variant == "existing marks"),
                "Preexisting marks were not preserved"
            );
            ensure!(
                fs::read(root.join("untouched.txt"))? == b"untouched.txt",
                "Unselected negative control changed"
            );
            let expected = if variant == "existing marks" {
                3
            } else if clears_marks || variant == "cancel search preserves marks" {
                1
            } else {
                2
            };
            ensure!(trash_infos(&root)?.len() == expected, "Wrong trashed range");
        }
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn mcd_uses_hjkl_and_an_explicit_search_mode() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-modal-tree-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for mode in ["motions", "search", "cancel search", "unmatched search"] {
            let root = fixture.join(mode);
            fs::create_dir(&root)?;
            fs::create_dir(root.join("home"))?;
            fs::create_dir_all(root.join("alpha/one"))?;
            let unique = format!(
                "target-{}",
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            );
            fs::create_dir_all(root.join(&unique).join("two"))?;
            let marker = root.join("parent-cwd");
            let mut session = Session::launch("/bin/bash", &root, &marker)?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b[21~")?;
            session.wait_for(start, b"[TREE]")?;
            let expected = match mode {
                "motions" => {
                    session.terminal.write_all(b"lllh\rq")?;
                    root.join("alpha")
                }
                "search" => {
                    session
                        .terminal
                        .write_all(format!("/{unique}\rll\rq").as_bytes())?;
                    root.join(&unique).join("two")
                }
                "unmatched search" => {
                    session
                        .terminal
                        .write_all(format!("l/not-found-{unique}\r\rq").as_bytes())?;
                    root.join("alpha")
                }
                _ => {
                    let start = session.output.len();
                    session
                        .terminal
                        .write_all(format!("l/{unique}").as_bytes())?;
                    session.wait_for(start, b"[TREE SEARCH]")?;
                    let start = session.output.len();
                    session.terminal.write_all(b"\x1b")?;
                    session.wait_for(start, b"[TREE]")?;
                    session.terminal.write_all(b"\rq")?;
                    root.join("alpha")
                }
            };
            session.wait_exit()?;
            eprintln!("Reading modal tree {mode}: {}", marker.display());
            ensure!(
                fs::read(marker)? == format!("{}\n", expected.display()).as_bytes(),
                "Wrong MCD directory for {mode}"
            );
        }
        Ok(())
    })();
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn f9_browser_picks_or_cancels_copy_move_destinations() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vimdir-f9-picker-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let mut case_index = 0;
        for (operation, shortcut) in [("copy", b"c"), ("move", b"M")] {
            for marked in [false, true] {
                for mode in [
                    "choose",
                    "button",
                    "hidden",
                    "history",
                    "cancel",
                    "cancel button",
                    "cancel both",
                    "edit chosen",
                ] {
                    if marked && mode == "edit chosen" {
                        continue;
                    }
                    case_index += 1;
                    let root = fixture.join(format!("case-{case_index}"));
                    fs::create_dir(&root)?;
                    fs::create_dir(root.join("home"))?;
                    let destination = root.join("destination space 한글");
                    fs::create_dir_all(destination.join("nested"))?;
                    fs::create_dir(destination.join(".hidden-dir"))?;
                    fs::write(destination.join("context.txt"), b"context payload")?;
                    for name in ["alpha.txt", "bravo.txt", "keep.txt"] {
                        fs::write(root.join(name), name)?;
                    }
                    let marker = root.join("parent-cwd");
                    let mut session = Session::launch("/bin/bash", &root, &marker)?;
                    session.terminal.write_all(b"/alpha\r")?;
                    if marked {
                        session.terminal.write_all(b"  ")?;
                    }
                    let start = session.output.len();
                    session.terminal.write_all(shortcut)?;
                    session.wait_for(start, b"[INPUT]")?;
                    let initial = if matches!(mode, "cancel" | "cancel button") && !marked {
                        destination.join("original-name.txt")
                    } else if matches!(mode, "cancel" | "cancel button" | "cancel both") {
                        destination.clone()
                    } else {
                        destination.join("not-created/new-file")
                    };
                    session.terminal.write_all(b"\x15")?;
                    session
                        .terminal
                        .write_all(initial.to_str().unwrap().as_bytes())?;
                    let start = session.output.len();
                    session.terminal.write_all(b"\x1b[20~")?;
                    session.wait_for(start, b"[DESTINATION]")?;
                    session.wait_for(start, b"context.txt")?;
                    ensure!(
                        session.screen.screen().contents().contains("F12Menu"),
                        "Picker must leave the main footer visible"
                    );
                    if mode == "hidden" {
                        let start = session.output.len();
                        session.terminal.write_all(b".")?;
                        wait_for_fresh_listing_ready(&mut session, start)?;
                        let start = session.output.len();
                        session.terminal.write_all(b"/hidden-dir\r")?;
                        session.wait_for(start, b"Choose destination [NORMAL]")?;
                        let start = session.output.len();
                        session.terminal.write_all(b"\r")?;
                        wait_for_fresh_listing_ready(&mut session, start)?;
                    } else {
                        // Enter from the list opens the folder, rather than accepting the destination.
                        let start = session.output.len();
                        session.terminal.write_all(b"/nested\r")?;
                        session.wait_for(start, b"Choose destination [NORMAL]")?;
                        let start = session.output.len();
                        session.terminal.write_all(b"\r")?;
                        wait_for_fresh_listing_ready(&mut session, start)?;
                        if mode == "history" {
                            for key in [b"H".as_slice(), b"L", b"\x7f"] {
                                let start = session.output.len();
                                session.terminal.write_all(key)?;
                                wait_for_fresh_listing_ready(&mut session, start)?;
                            }
                            // Returning to the parent highlights the folder just left.
                            let start = session.output.len();
                            session.terminal.write_all(b"\r")?;
                            wait_for_fresh_listing_ready(&mut session, start)?;
                        }
                    }
                    let start = session.output.len();
                    if matches!(mode, "cancel" | "cancel button" | "cancel both") {
                        session.terminal.write_all(if mode == "cancel button" {
                            b"\t\t\r"
                        } else {
                            b"\x1b"
                        })?;
                    } else if mode == "button" {
                        session.terminal.write_all(b"\t\r")?;
                    } else {
                        session.terminal.write_all(b"\x1b[20~")?;
                    }
                    session.wait_for(start, b"[INPUT]")?;
                    session.wait_for(start, b"Hidden:off")?;
                    ensure!(
                        session.screen.screen().contents().contains("Hidden:off"),
                        "Picker hidden toggle changed main browser settings"
                    );
                    ensure!(
                        fs::read(root.join("alpha.txt"))? == b"alpha.txt",
                        "Picker changed source before final acceptance"
                    );
                    ensure!(
                        fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                        "Picker changed marked source"
                    );
                    ensure!(
                        fs::read_dir(destination.join("nested"))?.next().is_none(),
                        "Choosing destination executed early"
                    );
                    if mode == "edit chosen" {
                        session.terminal.write_all(b"renamed.txt")?;
                    }
                    let start = session.output.len();
                    if mode == "cancel both" {
                        session.terminal.write_all(b"\x1b")?;
                        session.wait_for(start, b"[NORMAL]")?;
                    } else {
                        session.terminal.write_all(b"\r")?;
                        session.wait_for(start, b"Done")?;
                    }
                    session.finish()?;
                    eprintln!(
                        "Checking F9 {operation}, marked={marked}, {mode}: {}",
                        root.display()
                    );
                    ensure!(
                        fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
                        "Picker changed source/shell cwd"
                    );
                    ensure!(
                        fs::read(root.join("keep.txt"))? == b"keep.txt",
                        "Unselected source changed"
                    );
                    ensure!(
                        fs::read(destination.join("context.txt"))? == b"context payload",
                        "Displayed context file changed"
                    );
                    if mode == "cancel both" {
                        ensure!(
                            fs::read(root.join("alpha.txt"))? == b"alpha.txt"
                                && fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                            "Cancel lost marked sources"
                        );
                        ensure!(
                            fs::read_dir(&destination)?.count() == 3,
                            "Cancel wrote destination"
                        );
                        continue;
                    }
                    let directory = if mode == "hidden" {
                        destination.join(".hidden-dir")
                    } else if matches!(mode, "cancel" | "cancel button") {
                        destination.clone()
                    } else {
                        destination.join("nested")
                    };
                    let single_name = if mode == "edit chosen" {
                        Some("renamed.txt")
                    } else if matches!(mode, "cancel" | "cancel button") && !marked {
                        Some("original-name.txt")
                    } else {
                        None
                    };
                    let target = directory.join(single_name.unwrap_or("alpha.txt"));
                    ensure!(
                        fs::read(target)? == b"alpha.txt",
                        "Wrong chosen destination or edited filename"
                    );
                    ensure!(
                        root.join("alpha.txt").try_exists()? == (operation == "copy"),
                        "Wrong source handling"
                    );
                    if marked {
                        ensure!(
                            fs::read(directory.join("bravo.txt"))? == b"bravo.txt",
                            "Picker lost marked set"
                        );
                        ensure!(
                            root.join("bravo.txt").try_exists()? == (operation == "copy"),
                            "Wrong marked move handling"
                        );
                    } else {
                        ensure!(
                            fs::read(root.join("bravo.txt"))? == b"bravo.txt",
                            "Unmarked source changed"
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

#[test]
fn f9_browser_shows_files_but_disables_file_actions() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vimdir-f9-readonly-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        fs::create_dir(root.join("home"))?;
        let destination = root.join("destination");
        fs::create_dir(&destination)?;
        fs::write(destination.join("context.txt"), b"must remain unchanged")?;
        fs::write(root.join("alpha.txt"), b"source payload")?;
        let mut session = Session::launch("/bin/bash", &root, &root.join("parent-cwd"))?;
        let start = session.output.len();
        session.terminal.write_all(b"/alpha\rc")?;
        session.wait_for(start, b"[INPUT]")?;
        session.terminal.write_all(b"\x15")?;
        session
            .terminal
            .write_all(destination.to_str().unwrap().as_bytes())?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        let start = session.output.len();
        session.terminal.write_all(b"/context\r\r")?;
        session.wait_for(start, b"Files are shown for context")?;
        let forbidden: &[&[u8]] = &[
            b"c",
            b"C",
            b"\x1bc",
            b"\x1bm",
            b"\x1bd",
            b"\x1br",
            b"\x1bv",
            b"\x1b[2~",
            b"+",
            b"-",
            b"*",
            b"\x01",
            b"M",
            b"r",
            b"d",
            b"D",
            b"v",
            b" ",
            b":",
            b"!",
            b"\x1bOQ",
            b"\x1bOR",
            b"\x1bOS",
            b"\x1b[15~",
            b"\x1b[17~",
            b"\x1b[18~",
            b"\x1b[19~",
            b"\x1b[3~",
            b"\x1b[3;2~",
            b"\x1b[21~",
            b"\x1b[23~",
            b"\x1b[24~",
            b"\x12",
        ];
        for key in forbidden {
            let start = session.output.len();
            session.terminal.write_all(b"/context\r")?;
            session.wait_for(start, b"Search accepted")?;
            let start = session.output.len();
            session.terminal.write_all(key)?;
            session.wait_for(start, b"File actions are disabled")?;
            ensure!(
                !session.screen.screen().contents().contains("[CONFIRM]"),
                "File action opened a confirmation"
            );
        }
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading source and context after disabled actions: {}",
            root.display()
        );
        ensure!(
            fs::read(root.join("alpha.txt"))? == b"source payload",
            "Picker mutated source"
        );
        ensure!(
            fs::read(destination.join("context.txt"))? == b"must remain unchanged",
            "Picker mutated context file"
        );
        ensure!(
            fs::read_dir(&destination)?.count() == 1,
            "Picker created or copied an entry"
        );
        ensure!(trash_infos(&root)?.is_empty(), "Picker trashed a file");
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result
}

fn cross_fs_fixture() -> Result<(PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let stamp = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    );
    let source = test_temp_dir()?.join(format!("vimdir-cross-source-{stamp}"));
    let target_base = std::env::var_os("VIMDIR_CROSS_FS_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    eprintln!(
        "Preparing cross-FS test directory {}",
        target_base.display()
    );
    fs::create_dir_all(&target_base)?;
    let target = target_base.join(format!("vimdir-cross-target-{stamp}"));
    fs::create_dir(&source)?;
    fs::create_dir(&target)?;
    if fs::metadata(&source)?.dev() == fs::metadata(&target)?.dev() {
        fs::remove_dir(&source)?;
        fs::remove_dir(&target)?;
        bail!(
            "Cross-FS test requires distinct filesystems; set VIMDIR_CROSS_FS_TEST_DIR to a writable directory on another filesystem"
        );
    }
    Ok((source, target))
}

#[test]
fn cross_filesystem_move_requires_confirmation_before_copying() -> Result<()> {
    let (sources, destinations) = cross_fs_fixture()?;
    let result = (|| -> Result<()> {
        for choice in ["Yes", "default Cancel", "Esc"] {
            let source = sources.join(choice);
            fs::create_dir(&source)?;
            fs::create_dir(source.join("home"))?;
            let destination = destinations.join(choice);
            fs::create_dir(&destination)?;
            fs::write(source.join("alpha.txt"), b"cross filesystem payload")?;
            fs::write(source.join("keep.txt"), b"unselected control")?;
            let mut session = Session::launch("/bin/bash", &source, &source.join("parent-cwd"))?;
            let start = session.output.len();
            session.terminal.write_all(b"/alpha\rM")?;
            session.wait_for(start, b"[INPUT]")?;
            session.terminal.write_all(b"\x15")?;
            session
                .terminal
                .write_all(destination.to_str().unwrap().as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"\r")?;
            session.wait_for(start, b"may take a long time")?;
            eprintln!(
                "Reading source and destination before cross-FS confirmation: {} → {}",
                source.display(),
                destination.display()
            );
            ensure!(
                fs::read(source.join("alpha.txt"))? == b"cross filesystem payload",
                "Source changed before confirmation"
            );
            ensure!(
                fs::read_dir(&destination)?.next().is_none(),
                "Copy started before confirmation"
            );
            let start = session.output.len();
            session.terminal.write_all(match choice {
                "Yes" => b"y\r",
                "default Cancel" => b"\r",
                _ => b"\x1b",
            })?;
            if choice == "Yes" {
                session.wait_for(start, b"Done")?;
            } else {
                session.wait_for(start, b"[INPUT]")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
            }
            session.finish()?;
            ensure!(
                fs::read(source.join("keep.txt"))? == b"unselected control",
                "Unselected source modified"
            );
            if choice == "Yes" {
                ensure!(
                    fs::read(destination.join("alpha.txt"))? == b"cross filesystem payload",
                    "Destination payload lost"
                );
                ensure!(
                    !source.join("alpha.txt").try_exists()?,
                    "Confirmed move did not remove source"
                );
            } else {
                ensure!(
                    fs::read(source.join("alpha.txt"))? == b"cross filesystem payload",
                    "Cancel removed source"
                );
                ensure!(
                    fs::read_dir(&destination)?.next().is_none(),
                    "Cancel wrote destination"
                );
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(sources)?;
    fs::remove_dir_all(destinations)?;
    result
}

#[test]
fn cross_filesystem_batch_moves_files_directories_and_symlinks() -> Result<()> {
    use std::os::unix::fs::symlink;
    let (sources, destinations) = cross_fs_fixture()?;
    let result = (|| -> Result<()> {
        for mode in ["confirmed", "cancel and retry locally"] {
            let source = sources.join(mode);
            fs::create_dir(&source)?;
            fs::create_dir(source.join("home"))?;
            let destination = destinations.join(mode);
            fs::create_dir(&destination)?;
            fs::create_dir_all(source.join("bravo-dir/nested"))?;
            fs::write(source.join("bravo-dir/nested/data"), b"directory payload")?;
            let png_name = "vooy초대코드.png";
            let png_payload = b"\x89PNG\r\n\x1a\n\0\x01\xff";
            fs::write(source.join(png_name), png_payload)?;
            fs::write(
                source.join("keep.txt"),
                b"symlink target and unselected control",
            )?;
            symlink(source.join("keep.txt"), source.join("link"))?;
            let local = source.join("local-destination");
            fs::create_dir(&local)?;
            let mut session = Session::launch("/bin/bash", &source, &source.join("parent-cwd"))?;
            let start = session.output.len();
            session.terminal.write_all(b"/vooy\r /bravo\r /link\r M")?;
            session.wait_for(start, b"[INPUT]")?;
            session.terminal.write_all(b"\x15")?;
            session
                .terminal
                .write_all(destination.to_str().unwrap().as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"\r")?;
            session.wait_for(start, b"may take a long time")?;
            ensure!(
                fs::read_dir(&destination)?.next().is_none(),
                "Cross-FS batch started before consent"
            );
            ensure!(
                fs::read(source.join(png_name))? == png_payload,
                "Source removed before consent"
            );
            ensure!(
                source.join("bravo-dir/nested/data").try_exists()?
                    && source.join("link").symlink_metadata()?.is_symlink(),
                "Batch modified before consent"
            );
            let expected = if mode == "confirmed" {
                let start = session.output.len();
                session.terminal.write_all(b"y\r")?;
                session.wait_for(start, b"Done")?;
                destination.clone()
            } else {
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[INPUT]")?;
                ensure!(
                    fs::read_dir(&destination)?.next().is_none(),
                    "Cancel copied data"
                );
                session.terminal.write_all(b"\x15")?;
                session
                    .terminal
                    .write_all(local.to_str().unwrap().as_bytes())?;
                let start = session.output.len();
                session.terminal.write_all(b"\r")?;
                session.wait_for(start, b"Done")?;
                local.clone()
            };
            session.finish()?;
            eprintln!("Reading batch outputs for {mode}: {}", expected.display());
            ensure!(
                fs::read(expected.join(png_name))? == png_payload,
                "Unicode/binary payload lost"
            );
            ensure!(
                fs::read(expected.join("bravo-dir/nested/data"))? == b"directory payload",
                "Directory payload lost"
            );
            ensure!(
                fs::read_link(expected.join("link"))? == source.join("keep.txt"),
                "Symlink was followed or altered"
            );
            ensure!(
                fs::read(source.join("keep.txt"))? == b"symlink target and unselected control",
                "Symlink target/control modified"
            );
            for name in [png_name, "bravo-dir", "link"] {
                ensure!(
                    source.join(name).symlink_metadata().is_err(),
                    "Moved source {name} remains"
                );
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(sources)?;
    fs::remove_dir_all(destinations)?;
    result
}

#[test]
fn cross_filesystem_copy_failure_or_collision_preserves_sources() -> Result<()> {
    use std::{
        ffi::CString,
        os::unix::{ffi::OsStrExt, fs::FileTypeExt},
    };
    let (sources, destinations) = cross_fs_fixture()?;
    let result = (|| -> Result<()> {
        for failure in ["unsupported special file", "destination appeared"] {
            let source = sources.join(failure);
            fs::create_dir(&source)?;
            fs::create_dir(source.join("home"))?;
            let destination = destinations.join(failure);
            fs::create_dir(&destination)?;
            let name = if failure == "unsupported special file" {
                fs::create_dir(source.join("alpha-dir"))?;
                fs::write(
                    source.join("alpha-dir/good.txt"),
                    b"must survive failed copy",
                )?;
                let special = CString::new(source.join("alpha-dir/fifo").as_os_str().as_bytes())?;
                ensure!(
                    unsafe { libc::mkfifo(special.as_ptr(), 0o600) } == 0,
                    "Create FIFO failed"
                );
                "alpha-dir"
            } else {
                fs::write(source.join("alpha.txt"), b"original source")?;
                "alpha.txt"
            };
            let mut session = Session::launch("/bin/bash", &source, &source.join("parent-cwd"))?;
            let start = session.output.len();
            session.terminal.write_all(b"/alpha\rM")?;
            session.wait_for(start, b"[INPUT]")?;
            session.terminal.write_all(b"\x15")?;
            session
                .terminal
                .write_all(destination.to_str().unwrap().as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"\r")?;
            session.wait_for(start, b"may take a long time")?;
            if failure == "destination appeared" {
                fs::write(destination.join(name), b"existing destination control")?;
            }
            let start = session.output.len();
            session.terminal.write_all(b"y\r")?;
            session.wait_for(
                start,
                if failure == "unsupported special file" {
                    b"[VIMDIR-5]"
                } else {
                    b"Destination already exists"
                },
            )?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.finish()?;
            eprintln!(
                "Reading preserved source after {failure}: {}",
                source.display()
            );
            if failure == "unsupported special file" {
                ensure!(
                    fs::read(source.join("alpha-dir/good.txt"))? == b"must survive failed copy",
                    "Copy failure removed source contents"
                );
                ensure!(
                    source
                        .join("alpha-dir/fifo")
                        .symlink_metadata()?
                        .file_type()
                        .is_fifo(),
                    "Copy failure removed special source"
                );
            } else {
                ensure!(
                    fs::read(source.join(name))? == b"original source",
                    "Collision removed source"
                );
                ensure!(
                    fs::read(destination.join(name))? == b"existing destination control",
                    "Collision overwrote destination"
                );
            }
        }
        Ok(())
    })();
    fs::remove_dir_all(sources)?;
    fs::remove_dir_all(destinations)?;
    result
}

#[test]
fn slow_directory_shows_ascii_spinner_and_cancels_without_stale_actions() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vimdir-loading-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing loading fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let slow = root.join("slow");
        fs::create_dir(&slow)?;
        fs::write(root.join("keep.txt"), b"negative control: never delete")?;
        fs::write(slow.join("late.txt"), b"late result")?;
        let library = root.join("slow-directory.so");
        let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/slow_directory.c");
        eprintln!("Reading {}; writing {}", shim.display(), library.display());
        ensure!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-Wall", "-Werror"])
                .arg(&shim)
                .args(["-o"])
                .arg(&library)
                .arg("-ldl")
                .status()?
                .success(),
            "Compile directory gate"
        );
        let entered = root.join("entered");
        let release = root.join("release");
        let marker = root.join("cwd");
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &marker,
            &search_path,
            &[
                ("LD_PRELOAD", library.as_os_str()),
                ("VIMDIR_PROBE_SLOW_DIR", slow.as_os_str()),
                ("VIMDIR_PROBE_ENTERED", entered.as_os_str()),
                ("VIMDIR_PROBE_RELEASE", release.as_os_str()),
            ],
        )?;
        // Negative control: an ordinary read completes while the gate is closed.
        ensure!(
            !entered.exists(),
            "Gate unexpectedly blocked the ordinary directory"
        );
        session.terminal.write_all(b"/keep\r")?;
        let start = session.output.len();
        session.terminal.write_all(b":cd slow\r")?;
        session.wait_for(start, b"reading dir ")?;
        ensure!(
            entered.exists() && !release.exists(),
            "Slow read was not actually blocked"
        );
        let deadline = Instant::now() + Duration::from_millis(550);
        while Instant::now() < deadline {
            session.pump()?;
            thread::sleep(Duration::from_millis(20));
        }
        let phases: BTreeSet<_> = session
            .frames
            .iter()
            .filter(|(position, _)| *position > start)
            .flat_map(|(_, screen)| screen.lines())
            .filter_map(|line| {
                let (prefix, _) = line.split_once(" reading dir ")?;
                prefix.chars().last()
            })
            .collect();
        ensure!(
            phases.len() >= 3 && phases.iter().all(|c| "-\\|/".contains(*c)),
            "Spinner did not animate: {phases:?}"
        );
        // These would delete keep.txt if actions were applied to the old listing.
        session.terminal.write_all(b"Dy\r")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Directory read cancelled")?;
        eprintln!("Writing {}", release.display());
        fs::write(&release, b"release delayed result")?;
        thread::sleep(Duration::from_millis(200));
        session.pump()?;
        ensure!(
            !session.screen.screen().contents().contains("late.txt"),
            "Cancelled read replaced the listing"
        );
        session.finish()?;
        eprintln!(
            "Reading {} and {}",
            marker.display(),
            root.join("keep.txt").display()
        );
        ensure!(
            fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
            "Cancelled read changed shell cwd"
        );
        ensure!(
            fs::read(root.join("keep.txt"))? == b"negative control: never delete",
            "Action ran on stale entries"
        );
        // The same gate also exercises the nested F9 browser and startup.
        eprintln!("Removing {} and {}", release.display(), entered.display());
        fs::remove_file(&release)?;
        fs::remove_file(&entered)?;
        let environment = [
            ("LD_PRELOAD", library.as_os_str()),
            ("VIMDIR_PROBE_SLOW_DIR", slow.as_os_str()),
            ("VIMDIR_PROBE_ENTERED", entered.as_os_str()),
            ("VIMDIR_PROBE_RELEASE", release.as_os_str()),
        ];
        let mut picker =
            Session::launch_with_env("/bin/bash", &root, &marker, &search_path, &environment)?;
        picker.terminal.write_all(b"/keep\r c")?; // mark keep.txt, then copy
        picker.wait_for(0, b"[INPUT]")?;
        picker.terminal.write_all(b"\x15")?;
        picker
            .terminal
            .write_all(slow.to_str().unwrap().as_bytes())?;
        let start = picker.output.len();
        picker.terminal.write_all(b"\x1b[20~")?;
        picker.wait_for(start, b"reading dir ")?;
        ensure!(
            entered.exists() && !release.exists(),
            "Picker was not blocked"
        );
        picker.terminal.write_all(b"\x1b[20~Dy\r")?;
        thread::sleep(Duration::from_millis(100));
        picker.pump()?;
        ensure!(
            picker.screen.screen().contents().contains("[DESTINATION]"),
            "Pending picker accepted a stale directory"
        );
        let start = picker.output.len();
        picker.terminal.write_all(b"\x1b")?;
        picker.wait_for(start, b"[INPUT]")?;
        ensure!(
            picker
                .screen
                .screen()
                .contents()
                .contains(slow.to_str().unwrap()),
            "Picker changed destination input"
        );
        eprintln!("Writing {}", release.display());
        fs::write(&release, b"release picker")?;
        let start = picker.output.len();
        picker.terminal.write_all(b"\x1b")?;
        picker.wait_for(start, b"1 marked")?;
        picker.finish()?;
        ensure!(
            !slow.join("keep.txt").exists(),
            "Cancelled picker executed copy"
        );
        eprintln!("Removing {} and {}", release.display(), entered.display());
        fs::remove_file(&release)?;
        fs::remove_file(&entered)?;
        let mut startup =
            Session::launch_with_env("/bin/bash", &slow, &marker, &search_path, &environment)?;
        startup.wait_for(0, b"reading dir ")?;
        ensure!(
            entered.exists(),
            "Startup did not block in the directory reader"
        );
        startup.finish()?; // quitting must not wait for the gated worker
        Ok(())
    })();
    eprintln!("Removing {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn capped_browser_and_f9_search_beyond_the_display_limit() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vimdir-limit-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing limit fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let large = root.join("large");
        fs::create_dir(&large)?;
        for index in 0..5005 {
            fs::create_dir(large.join(format!("folder-{index:05}")))?;
        }
        // Independent enumeration identifies a target beyond the loader's cap.
        eprintln!("Reading directory {}", large.display());
        let beyond = fs::read_dir(&large)?
            .nth(5002)
            .context("Fixture must exceed cap")??
            .path();
        let name = beyond.file_name().unwrap().to_str().unwrap();
        fs::write(root.join("source.txt"), b"copy payload")?;
        let marker = root.join("cwd");
        let mut session = Session::launch("/bin/bash", &root, &marker)?;
        session.terminal.write_all(b"/source\rc")?;
        session.wait_for(0, b"[INPUT]")?;
        session.terminal.write_all(b"\x15")?;
        session
            .terminal
            .write_all(large.to_str().unwrap().as_bytes())?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?; // F9
        session.wait_for(start, b"LIMIT 5000")?;
        let start = session.output.len();
        session.terminal.write_all(format!("/{name}").as_bytes())?;
        session.wait_for(start, name.as_bytes())?;
        // Wait for a completed result, rather than matching the query field.
        session.wait_for(start, b"Search results")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"LIMIT 5000")?;
        let start = session.output.len();
        session.terminal.write_all(format!("/{name}").as_bytes())?;
        session.wait_for(start, b"Search results")?;
        session.terminal.write_all(b"\r")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, format!("Directory: {}", beyond.display()).as_bytes())?;
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        eprintln!("Reading {}", beyond.join("source.txt").display());
        ensure!(
            fs::read(beyond.join("source.txt"))? == b"copy payload",
            "F9 did not find the beyond-cap directory"
        );
        ensure!(
            root.join("source.txt").exists(),
            "Chooser changed the source"
        );
        let start = session.output.len();
        session.terminal.write_all(b":cd large\r")?;
        session.wait_for(start, b"LIMIT 5000")?;
        // Marks apply only to the displayed entries, and clearing is still usable.
        let start = session.output.len();
        session.terminal.write_all(b"\x01")?;
        session.wait_for(start, b"5000 marked")?;
        session.terminal.write_all(b"\x01")?;
        let start = session.output.len();
        session.terminal.write_all(format!("/{name}").as_bytes())?;
        session.wait_for(start, b"Search results")?;
        session.terminal.write_all(b"\r")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, format!("Directory: {}", beyond.display()).as_bytes())?;
        session.finish()?;
        eprintln!("Reading {}", marker.display());
        ensure!(
            fs::read(&marker)? == format!("{}\n", beyond.display()).as_bytes(),
            "Main browser could not navigate beyond cap"
        );
        Ok(())
    })();
    eprintln!("Removing {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn symlink_navigation_keeps_the_browsed_parent() -> Result<()> {
    use std::os::unix::fs::symlink;
    let fixture = test_temp_dir()?.join(format!(
        "vd-link-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing symlink navigation fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let browser = fixture.join("browser");
        let target = fixture.join("physical/deep");
        let alias = browser.join("shortcut");
        fs::create_dir_all(browser.join("plain"))?;
        fs::create_dir_all(target.join("child"))?;
        symlink(&target, &alias)?;
        ensure!(
            target.parent() != Some(browser.as_path()),
            "Symlink fixture needs different logical and physical parents"
        );
        let marker = fixture.join("cwd");
        let logical_marker = fixture.join("logical-cwd");
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        for shell in ["/bin/bash", "/bin/zsh", "/bin/sh"] {
            for case in [
                "backspace",
                "parent entry",
                "colon parent",
                "nested parent",
                "history",
                "shell noop",
                "shell parent",
                "shell entry",
                "direct exit",
                "failed navigation",
                "MCD cancel",
                "typed logical parent",
                "ordinary directory",
                "startup PWD",
            ] {
                let startup = case == "startup PWD";
                let environment = [
                    ("VIMDIR_TEST_LOGICAL_MARKER", logical_marker.as_os_str()),
                    (
                        "VIMDIR_TEST_START_IN_SHELL",
                        std::ffi::OsStr::new(if startup { "yes" } else { "no" }),
                    ),
                ];
                let mut session = Session::launch_with_env(
                    shell,
                    if startup { &alias } else { &browser },
                    &marker,
                    &search_path,
                    &environment,
                )?;
                if startup {
                    session.wait_for(0, format!("Path {}", alias.display()).as_bytes())?;
                } else if case == "ordinary directory" {
                    let start = session.output.len();
                    session.terminal.write_all(b":cd plain\r")?;
                    session.wait_for(
                        start,
                        format!("Directory: {}", browser.join("plain").display()).as_bytes(),
                    )?;
                } else if case != "shell entry" && case != "typed logical parent" {
                    session.terminal.write_all(b"/shortcut\r")?;
                    let start = session.output.len();
                    session.terminal.write_all(b"\r")?;
                    session
                        .wait_for(start, format!("Directory: {}", alias.display()).as_bytes())?;
                }
                let expected_logical = match case {
                    "parent entry" => {
                        let start = session.output.len();
                        session.terminal.write_all(b"gg\r")?;
                        session.wait_for(
                            start,
                            format!("Directory: {}", browser.display()).as_bytes(),
                        )?;
                        &browser
                    }
                    "colon parent" | "typed logical parent" => {
                        let start = session.output.len();
                        session.terminal.write_all(if case == "colon parent" {
                            b":cd ..\r"
                        } else {
                            b":cd shortcut/..\r"
                        })?;
                        session.wait_for(
                            start,
                            format!("Directory: {}", browser.display()).as_bytes(),
                        )?;
                        &browser
                    }
                    "direct exit" | "startup PWD" => &alias,
                    "history" => {
                        let start = session.output.len();
                        session.terminal.write_all(b"H")?;
                        session.wait_for(
                            start,
                            format!("Directory: {}", browser.display()).as_bytes(),
                        )?;
                        let start = session.output.len();
                        session.terminal.write_all(b"L")?;
                        session.wait_for(
                            start,
                            format!("Directory: {}", alias.display()).as_bytes(),
                        )?;
                        &alias
                    }
                    "shell parent" => {
                        session.shell_command("cd ..")?;
                        &browser
                    }
                    _ => {
                        match case {
                            "nested parent" => {
                                let start = session.output.len();
                                session.terminal.write_all(b":cd child\r")?;
                                session.wait_for(
                                    start,
                                    format!("Directory: {}", alias.join("child").display())
                                        .as_bytes(),
                                )?;
                                let start = session.output.len();
                                session.terminal.write_all(b"\x7f")?;
                                session.wait_for(
                                    start,
                                    format!("Directory: {}", alias.display()).as_bytes(),
                                )?;
                            }
                            "shell noop" => session.shell_command(":")?,
                            "shell entry" => session.shell_command("cd shortcut")?,
                            "failed navigation" => {
                                let start = session.output.len();
                                session.terminal.write_all(b":cd missing\r")?;
                                session.wait_for(start, b"[VIMDIR-6]")?;
                            }
                            "MCD cancel" => {
                                let start = session.output.len();
                                session.terminal.write_all(b"\x1b[21~")?;
                                session.wait_for(start, b"[TREE]")?;
                                let start = session.output.len();
                                session.terminal.write_all(b"\x1b")?;
                                session.wait_for(start, b"[NORMAL]")?;
                            }
                            _ => {}
                        }
                        let start = session.output.len();
                        session.terminal.write_all(b"\x7f")?;
                        session.wait_for(
                            start,
                            format!("Directory: {}", browser.display()).as_bytes(),
                        )?;
                        &browser
                    }
                };
                session.finish()?;
                eprintln!(
                    "Reading {} and {} for {shell} {case}",
                    marker.display(),
                    logical_marker.display()
                );
                let expected_physical = if expected_logical == &alias {
                    &target
                } else {
                    &browser
                };
                ensure!(
                    fs::read(&marker)? == format!("{}\n", expected_physical.display()).as_bytes(),
                    "Wrong physical cwd for {shell} {case}"
                );
                ensure!(
                    fs::read(&logical_marker)?
                        == format!("{}\n", expected_logical.display()).as_bytes(),
                    "Wrong logical cwd for {shell} {case}"
                );
            }
        }
        Ok(())
    })();
    eprintln!("Removing symlink navigation fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn symlink_destination_browser_keeps_logical_navigation_and_typed_path() -> Result<()> {
    use std::os::unix::fs::symlink;
    let fixture = test_temp_dir()?.join(format!(
        "vd-link-f9-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing F9 symlink fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let browser = fixture.join("browser");
        let target = fixture.join("physical/deep");
        let alias = browser.join("shortcut");
        fs::create_dir(&browser)?;
        fs::create_dir_all(&target)?;
        symlink(&target, &alias)?;
        fs::write(browser.join("source.txt"), b"source payload")?;
        let marker = fixture.join("cwd");
        let mut session = Session::launch("/bin/bash", &browser, &marker)?;
        session.terminal.write_all(b"/source\rc")?;
        session.wait_for(0, b"[INPUT]")?;
        session.terminal.write_all(b"\x15")?;
        session
            .terminal
            .write_all(alias.join("not-created").as_os_str().as_encoded_bytes())?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .contains(&format!("Path {}", alias.display())),
            "F9 resolved the typed symlink path"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x7f")?;
        session.wait_for(
            start,
            format!("Directory: {}", browser.display()).as_bytes(),
        )?;
        session.terminal.write_all(b"/shortcut\r")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, format!("Directory: {}", alias.display()).as_bytes())?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[INPUT]")?;
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .contains(&format!("{}/", alias.display())),
            "F9 did not return the logical destination path"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        session.finish()?;
        eprintln!(
            "Reading source, target and cwd: {} {} {}",
            browser.join("source.txt").display(),
            target.join("source.txt").display(),
            marker.display()
        );
        ensure!(
            fs::read(target.join("source.txt"))? == b"source payload",
            "Copy through symlink destination failed"
        );
        ensure!(
            fs::read(browser.join("source.txt"))? == b"source payload",
            "Copy changed source"
        );
        ensure!(
            fs::read(&marker)? == format!("{}\n", browser.display()).as_bytes(),
            "F9 changed source cwd"
        );
        Ok(())
    })();
    eprintln!("Removing F9 symlink fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn external_pager_receives_the_file_and_returns_without_an_extra_prompt() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = test_temp_dir()?.join(format!(
        "vd-pager-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing pager fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let bin = fixture.join("bin");
        fs::create_dir(&bin)?;
        let pager = bin.join("pager tool");
        eprintln!("Writing pager executable {}", pager.display());
        fs::write(
            &pager,
            r#"#!/bin/sh
set -eu
printf '%s\0' "$@" > "$PAGER_RECORD/args"
pwd -L > "$PAGER_RECORD/cwd"
printf '%s\0' "${LESSOPEN-}" "${LESSCLOSE-}" "${LESS-}" > "$PAGER_RECORD/env"
for pager_file do :; done
cat -- "$pager_file" > "$PAGER_RECORD/payload"
printf 'PAGER_READY\n'
IFS= read -r response
printf 'PAGER_DONE\n'
exit "${PAGER_EXIT_CODE:-0}"
"#,
        )?;
        fs::set_permissions(&pager, fs::Permissions::from_mode(0o700))?;
        symlink(&pager, bin.join("less"))?;
        let search_path = std::env::join_paths(std::iter::once(bin.clone()).chain(
            std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
        ))?;
        let payload = [0, 255, b'\n'].repeat(1024 * 1024);
        for case in [
            "default F3",
            "configured Enter",
            "Alt+V",
            "menu",
            "failing pager",
        ] {
            let real = fixture.join(case);
            let root = fixture.join(format!("{case}-link"));
            fs::create_dir(&real)?;
            symlink(&real, &root)?;
            let source = root.join("source1 ' $(touch PWNED) 한글.txt");
            eprintln!("Writing pager source {}", source.display());
            fs::write(&source, &payload)?;
            fs::write(root.join("source2.txt"), b"second marked file")?;
            fs::write(root.join("keep.txt"), b"unmarked negative control")?;
            let marker = fixture.join(format!("{case}-cwd"));
            let pager_command = format!("'{}' --flag 'two words'", pager.display());
            let mut environment = vec![
                ("PAGER_RECORD", real.as_os_str()),
                ("LESSOPEN", std::ffi::OsStr::new("custom-lessopen %s")),
                ("LESSCLOSE", std::ffi::OsStr::new("custom-lessclose %s")),
                ("LESS", std::ffi::OsStr::new("-R")),
                (
                    "PAGER_EXIT_CODE",
                    std::ffi::OsStr::new(if case == "failing pager" { "17" } else { "0" }),
                ),
            ];
            if case != "default F3" {
                environment.push(("PAGER", std::ffi::OsStr::new(&pager_command)));
            }
            let mut session =
                Session::launch_with_env("/bin/bash", &root, &marker, &search_path, &environment)?;
            session
                .terminal
                .write_all(b"/source1\r /source2\r /source1\r")?;
            session.wait_for(0, b"2 marked")?;
            let start = session.output.len();
            session.terminal.write_all(match case {
                "configured Enter" => b"\r",
                "Alt+V" => b"\x1bv",
                "menu" => b"\x1b[24~jjjjj\r",
                _ => b"\x1bOR",
            })?;
            session.wait_for(start, b"PAGER_READY")?;
            eprintln!("Reading pager records in {}", real.display());
            let args = fs::read(real.join("args"))?;
            let args: Vec<_> = args.split(|b| *b == 0).filter(|s| !s.is_empty()).collect();
            let expected_args: Vec<&[u8]> = if case == "default F3" {
                vec![source.as_os_str().as_encoded_bytes()]
            } else {
                vec![
                    b"--flag",
                    b"two words",
                    source.as_os_str().as_encoded_bytes(),
                ]
            };
            ensure!(
                args == expected_args,
                "Wrong pager arguments for {case}: {args:?}"
            );
            ensure!(
                fs::read(real.join("payload"))? == payload,
                "Pager did not receive the complete file"
            );
            ensure!(
                fs::read(real.join("cwd"))? == format!("{}\n", root.display()).as_bytes(),
                "Pager lost logical cwd"
            );
            ensure!(
                fs::read(real.join("env"))? == b"custom-lessopen %s\0custom-lessclose %s\0-R\0",
                "Pager environment was modified"
            );
            let start = session.output.len();
            session.terminal.write_all(b"quit\r")?;
            if case == "failing pager" {
                session.wait_for(start, b"Operation failed")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
            } else {
                session.wait_for(start, b"F12Menu")?;
            }
            ensure!(
                !session.output[start..]
                    .windows(b"Press Enter to return".len())
                    .any(|s| s == b"Press Enter to return"),
                "Pager required an extra Enter"
            );
            ensure!(
                session.screen.screen().contents().contains("2 marked"),
                "Pager lost marks"
            );
            session.rename_current("renamed.txt")?;
            session.finish()?;
            eprintln!(
                "Reading pager result files in {} and {}",
                real.display(),
                marker.display()
            );
            ensure!(
                fs::read(root.join("renamed.txt"))? == payload && !source.exists(),
                "Pager lost cursor position"
            );
            ensure!(
                fs::read(root.join("source2.txt"))? == b"second marked file",
                "Pager changed another marked file"
            );
            ensure!(
                fs::read(root.join("keep.txt"))? == b"unmarked negative control",
                "Pager changed unselected file"
            );
            ensure!(
                !root.join("PWNED").exists(),
                "Filename was interpreted as shell code"
            );
            ensure!(
                fs::read(&marker)? == format!("{}\n", real.display()).as_bytes(),
                "Pager changed browser cwd"
            );
        }
        Ok(())
    })();
    eprintln!("Removing pager fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn invalid_or_missing_pager_reports_an_error_and_restores_the_browser() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-pager-error-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing pager error fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        for (index, (pager, message)) in [
            ("missing-vimdir-pager-executable", "Pager"),
            ("", "PAGER must name a program"),
            ("less 'unterminated", "Invalid PAGER"),
            ("''", "PAGER must name a program"),
        ]
        .into_iter()
        .enumerate()
        {
            let source = root.join(format!("source-{index}.txt"));
            let renamed = root.join(format!("renamed-{index}.txt"));
            let marker = root.join(format!("cwd-{index}"));
            fs::write(&source, b"unchanged payload")?;
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &marker,
                &search_path,
                &[("PAGER", std::ffi::OsStr::new(pager))],
            )?;
            session
                .terminal
                .write_all(format!("/source-{index}\r").as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1bOR")?;
            session.wait_for(start, b"Operation failed")?;
            session.wait_for(start, message.as_bytes())?;
            ensure!(
                !session.output[start..]
                    .windows(b"Press Enter to return".len())
                    .any(|s| s == b"Press Enter to return"),
                "Pager launch failure waited for Enter"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.rename_current(renamed.file_name().unwrap().to_str().unwrap())?;
            session.finish()?;
            eprintln!("Reading {} and {}", renamed.display(), marker.display());
            ensure!(
                fs::read(&renamed)? == b"unchanged payload" && !source.exists(),
                "Pager failure lost cursor or modified source"
            );
            ensure!(
                fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
                "Pager failure changed cwd"
            );
        }
        Ok(())
    })();
    eprintln!("Removing pager error fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn real_less_binary_prompt_explains_choices_and_default() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-less-prompt-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing real less prompt fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        let less = std::env::split_paths(&search_path)
            .map(|p| p.join("less"))
            .find(|p| p.is_file())
            .context("This regression test requires the real less executable")?;
        for (case, answer) in [
            ("Enter", b"\r".as_slice()),
            ("No", b"n\r".as_slice()),
            ("Yes", b"y\r".as_slice()),
            ("text", b"".as_slice()),
        ] {
            let source = root.join(format!("source-{case}"));
            let marker = root.join(format!("cwd-{case}"));
            let mut payload = if case == "text" {
                Vec::new()
            } else {
                vec![0; 16]
            };
            payload.extend_from_slice(b"PAGER_PAYLOAD_MARKER\n");
            fs::write(&source, &payload)?;
            let environment = [
                ("PAGER", less.as_os_str()),
                ("LESS", std::ffi::OsStr::new("")),
                ("LESSOPEN", std::ffi::OsStr::new("")),
                ("LESSCLOSE", std::ffi::OsStr::new("")),
                ("LESSMSG", std::ffi::OsStr::new("")),
                ("LC_ALL", std::ffi::OsStr::new("C")),
            ];
            let mut session =
                Session::launch_with_env("/bin/bash", &root, &marker, &search_path, &environment)?;
            session
                .terminal
                .write_all(format!("/source-{case}\r").as_bytes())?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1bOR")?;
            session.wait_for(start, b"Binary-file question [y/N]")?;
            session.wait_for(start, b"Enter alone = cancel (default No)")?;
            if case != "text" {
                session.wait_for(start, b"See it anyway?")?;
                ensure!(
                    !session.output[start..]
                        .windows(b"PAGER_PAYLOAD_MARKER".len())
                        .any(|w| w == b"PAGER_PAYLOAD_MARKER"),
                    "Binary data appeared before confirmation"
                );
                session.terminal.write_all(answer)?;
            }
            if case == "Yes" || case == "text" {
                session.wait_for(start, b"PAGER_PAYLOAD_MARKER")?;
                if case == "text" {
                    ensure!(
                        !session.output[start..]
                            .windows(b"See it anyway?".len())
                            .any(|w| w == b"See it anyway?"),
                        "Text file triggered binary confirmation"
                    );
                }
                let start = session.output.len();
                session.terminal.write_all(b"q")?;
                session.wait_for(start, b"F12Menu")?;
            } else {
                session.wait_for(start, b"less: file declined or could not be viewed")?;
                ensure!(
                    !session.output[start..]
                        .windows(b"Operation failed".len())
                        .any(|w| w == b"Operation failed"),
                    "Declining opened an error dialog"
                );
                ensure!(
                    !session.output[start..]
                        .windows(b"PAGER_PAYLOAD_MARKER".len())
                        .any(|w| w == b"PAGER_PAYLOAD_MARKER"),
                    "Declining displayed binary data"
                );
            }
            session.finish()?;
            eprintln!("Reading {} and {}", source.display(), marker.display());
            ensure!(fs::read(&source)? == payload, "Viewing changed source");
            ensure!(
                fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
                "Viewing changed cwd"
            );
        }
        Ok(())
    })();
    eprintln!("Removing real less prompt fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn configured_extension_viewers_receive_literal_arguments_and_unmatched_files_use_pager()
-> Result<()> {
    use std::os::unix::{ffi::OsStringExt, fs::PermissionsExt};
    let fixture = test_temp_dir()?.join(format!(
        "vd-config-viewer-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing configured viewer fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let program = fixture.join("viewer tool");
        eprintln!("Writing viewer executable {}", program.display());
        fs::write(
            &program,
            r#"#!/bin/sh
set -eu
printf '%s\0' "$@" > "$VIEWER_RECORD/args"
pwd -L > "$VIEWER_RECORD/cwd"
for value do
    if [ -f "$value" ]; then cat -- "$value" > "$VIEWER_RECORD/payload"; fi
done
printf 'VIEWER_RUNNING\n'
IFS= read -r response
"#,
        )?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        let cases: [(&str, std::ffi::OsString, &str); 7] = [
            ("pdf", "file ' $(touch PWNED).PDF".into(), "PDF"),
            ("compound", "file.TAR.GZ".into(), "TAR"),
            ("short", "file.Gz".into(), "GZ"),
            ("fallback", "file.pdf.bak".into(), "PAGER"),
            ("no extension", "file".into(), "PAGER"),
            (
                "non utf8",
                std::ffi::OsString::from_vec(b"file-\xff.pDf".to_vec()),
                "PDF",
            ),
            ("xdg", "file.Pdf".into(), "PDF"),
        ];
        for (case, filename, expected_tag) in cases {
            let root = fixture.join(case);
            let home_config = root.join("home/.config/vimdir/config.yaml");
            let xdg = root.join("xdg");
            let config = if case == "xdg" {
                xdg.join("vimdir/config.yaml")
            } else {
                home_config.clone()
            };
            fs::create_dir_all(config.parent().unwrap())?;
            let source = root.join(filename);
            let marker = fixture.join(format!("{case}-cwd"));
            fs::write(&source, b"original payload")?;
            eprintln!("Writing viewer configuration {}", config.display());
            fs::write(
                &config,
                format!(
                    "viewers:\n  pdf:\n    command: [\"{}\", PDF, '$path', '$HOME']\n  gz:\n    command: [\"{}\", GZ, '$path', '$HOME']\n  tar.gz:\n    command: [\"{}\", TAR, '$path', '$HOME']\n",
                    program.display(),
                    program.display(),
                    program.display()
                ),
            )?;
            if case == "xdg" {
                fs::create_dir_all(home_config.parent().unwrap())?;
                eprintln!(
                    "Writing negative control configuration {}",
                    home_config.display()
                );
                fs::write(
                    &home_config,
                    "viewers: {pdf: {command: [must-not-run, '$path']}}",
                )?;
            }
            let pager = format!("'{}' PAGER", program.display());
            let mut environment = vec![
                ("PAGER", std::ffi::OsStr::new(&pager)),
                ("VIEWER_RECORD", root.as_os_str()),
            ];
            if case == "xdg" {
                environment.push(("XDG_CONFIG_HOME", xdg.as_os_str()));
            }
            let mut session =
                Session::launch_with_env("/bin/bash", &root, &marker, &search_path, &environment)?;
            session.terminal.write_all(b"G")?; // sole regular file; directories sort first
            let start = session.output.len();
            session.terminal.write_all(b"\x1bOR")?;
            session.wait_for(start, b"VIEWER_RUNNING")?;
            eprintln!("Reading viewer arguments and payload in {}", root.display());
            let args = fs::read(root.join("args"))?;
            let args: Vec<_> = args
                .split(|b| *b == 0)
                .filter(|arg| !arg.is_empty())
                .collect();
            let mut expected = vec![
                expected_tag.as_bytes(),
                source.as_os_str().as_encoded_bytes(),
            ];
            if expected_tag != "PAGER" {
                expected.push(b"$HOME");
            }
            ensure!(
                args == expected,
                "Wrong viewer or arguments for {case}: {args:?}"
            );
            ensure!(
                fs::read(root.join("payload"))? == b"original payload",
                "Viewer received the wrong file"
            );
            // Config is a session snapshot: changing the file cannot alter this invocation.
            if case == "pdf" {
                eprintln!("Rewriting configuration {}", config.display());
                fs::write(
                    &config,
                    "viewers: {pdf: {command: [must-not-run, '$path']}}",
                )?;
            }
            let start = session.output.len();
            session.terminal.write_all(b"quit\r")?;
            session.wait_for(start, b"F12Menu")?;
            if case == "pdf" {
                let start = session.output.len();
                session.terminal.write_all(b"\x1bOR")?;
                session.wait_for(start, b"VIEWER_RUNNING")?;
                let start = session.output.len();
                session.terminal.write_all(b"quit\r")?;
                session.wait_for(start, b"F12Menu")?;
            }
            session.finish()?;
            eprintln!(
                "Reading source and shell cwd {} {}",
                source.display(),
                marker.display()
            );
            ensure!(
                fs::read(&source)? == b"original payload" && !root.join("PWNED").exists(),
                "Viewer modified data or evaluated the filename"
            );
            ensure!(
                fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
                "Viewer changed browser cwd"
            );
        }
        Ok(())
    })();
    eprintln!("Removing configured viewer fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn missing_configured_viewer_does_not_silently_use_the_pager() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-viewer-missing-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let config = root.join("home/.config/vimdir/config.yaml");
    eprintln!(
        "Writing missing-viewer fixtures and configuration {}",
        config.display()
    );
    fs::create_dir_all(config.parent().unwrap())?;
    let result = (|| -> Result<()> {
        fs::write(
            &config,
            "viewers: {pdf: {command: [missing-vimdir-configured-viewer, '$path']}}",
        )?;
        let source = root.join("document.PDF");
        fs::write(&source, b"original data")?;
        let marker = root.join("cwd");
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &marker,
            &search_path,
            &[(
                "PAGER",
                std::ffi::OsStr::new("missing-fallback-must-not-run"),
            )],
        )?;
        session.terminal.write_all(b"G")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOR")?;
        session.wait_for(start, b"Operation failed")?;
        session.wait_for(start, b"missing-vimdir-configured-viewer")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("missing-fallback-must-not-run"),
            "Missing association fell through to pager"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.rename_current("renamed.PDF")?;
        session.finish()?;
        eprintln!(
            "Reading renamed source {}",
            root.join("renamed.PDF").display()
        );
        ensure!(
            fs::read(root.join("renamed.PDF"))? == b"original data",
            "Viewer failure damaged file or cursor"
        );
        Ok(())
    })();
    eprintln!("Removing missing-viewer fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn shell_filename_arguments_preserve_the_highlighted_path() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-shell-path-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing shell filename fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    let result = (|| -> Result<()> {
        let source = root.join("source ' $(touch PWNED) 한글.txt");
        fs::write(&source, b"untouched source")?;
        let marker = root.join("cwd");
        let mut session = Session::launch("/bin/bash", &root, &marker)?;
        session.terminal.write_all(b"G")?;
        session.shell_command("printf '%s\\0' $@ > \"$HOME/args\"")?;
        session.finish()?;
        eprintln!(
            "Reading argument record {}",
            root.join("home/args").display()
        );
        let mut expected = source.as_os_str().as_encoded_bytes().to_vec();
        expected.push(0);
        ensure!(
            fs::read(root.join("home/args"))? == expected,
            "Shell arguments did not contain the highlighted path"
        );
        ensure!(
            !root.join("PWNED").exists(),
            "Filename was evaluated as shell code"
        );
        Ok(())
    })();
    eprintln!("Removing shell filename fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn shell_filename_arguments_cover_marks_copy_first_path_and_cancellation() -> Result<()> {
    use std::os::unix::{ffi::OsStringExt, fs::symlink};
    let fixture = test_temp_dir()?.join(format!(
        "vd-shell-args-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing shell argument fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for (index, shell) in ["/bin/bash", "/bin/zsh", "/bin/sh"].into_iter().enumerate() {
            let real = fixture.join(format!("real-{index}"));
            let root = fixture.join(format!("alias-{index}"));
            fs::create_dir_all(real.join("home/copied"))?;
            fs::create_dir(real.join("directory space"))?;
            symlink(&real, &root)?;
            let names: Vec<std::ffi::OsString> = vec![
                "alpha space ' \" 한글.txt".into(),
                "beta $(touch PWNED) [*]?;!.txt".into(),
                "gamma\nline.txt".into(),
                std::ffi::OsString::from_vec(b"delta-\xff.txt".to_vec()),
            ];
            let mut sources = Vec::new();
            for (index, name) in names.into_iter().enumerate() {
                let source = root.join(name);
                eprintln!("Writing source {source:?}");
                fs::write(&source, format!("payload-{index}"))?;
                sources.push(source);
            }
            let keep = root.join("keep.txt");
            fs::write(&keep, b"unselected negative control")?;
            let marker = fixture.join(format!("cwd-{index}"));
            let mut session = Session::launch(shell, &root, &marker)?;
            session
                .terminal
                .write_all(b"/alpha\r /beta\r /gamma\r /delta\r /keep\r")?;
            session.wait_for(0, b"4 marked")?;
            let start = session.output.len();
            session.terminal.write_all(b"!")?;
            session.wait_for(start, b"4 paths")?;
            ensure!(
                session.screen.screen().contents().contains("$@ files")
                    && session.screen.screen().contents().contains("$1 first file"),
                "Shell dialog lacks macro hints"
            );
            session.terminal.write_all(b"touch PWNED")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            ensure!(!root.join("PWNED").exists(), "Cancelled command executed");
            ensure!(
                session.screen.screen().contents().contains("4 marked"),
                "Cancellation cleared marks"
            );
            session.shell_command("printf '%s' \"$#\" > \"$HOME/count\"; for arg do printf '%s\\0' \"$arg\"; done > \"$HOME/args\"; printf '%s\\0' $1 > \"$HOME/first\"; cp -- $@ \"$HOME/copied/\"")?;
            session.shell_command("printf '%s\\0' \"${@}\" > \"$HOME/native-args\"; printf '%s\\0' \"${1}\" > \"$HOME/native-first\"; printf '%s\\0' '$@' '$1' > \"$HOME/macro-literals\"")?;
            sources.sort();
            let mut expected_args = Vec::new();
            for source in &sources {
                expected_args.extend_from_slice(source.as_os_str().as_encoded_bytes());
                expected_args.push(0);
            }
            eprintln!(
                "Reading shell argument records in {}",
                root.join("home").display()
            );
            ensure!(
                fs::read(root.join("home/count"))? == b"4",
                "Command text leaked into positional parameters for {shell}"
            );
            ensure!(
                fs::read(root.join("home/args"))? == expected_args,
                "Wrong argument bytes or ordering for {shell}"
            );
            let mut expected_first = sources[0].as_os_str().as_encoded_bytes().to_vec();
            expected_first.push(0);
            ensure!(
                fs::read(root.join("home/first"))? == expected_first,
                "$1 was not the first selected path"
            );
            eprintln!(
                "Reading native-expression and literal-macro records in {}",
                root.join("home").display()
            );
            ensure!(
                fs::read(root.join("home/native-args"))? == expected_args
                    && fs::read(root.join("home/native-first"))? == expected_first,
                "Braced native shell expressions were changed"
            );
            ensure!(
                fs::read(root.join("home/macro-literals"))? == b"\"$@\"\0\"$1\"\0",
                "Macros did not use the documented literal replacement semantics"
            );
            for source in &sources {
                let copy = root.join("home/copied").join(source.file_name().unwrap());
                eprintln!("Reading source {source:?} and copy {copy:?}");
                ensure!(
                    fs::read(source)? == fs::read(copy)?,
                    "Copy did not receive the literal filename"
                );
            }
            ensure!(
                !root.join("home/copied/keep.txt").exists() && !root.join("PWNED").exists(),
                "Shell expanded a filename or copied an unselected file"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x01/keep\r!")?; // clear all marks, then cursor fallback
            session.wait_for(start, b"1 path")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.shell_command("printf '%s\\0' $@ > \"$HOME/cursor\"")?;
            let mut expected_cursor = keep.as_os_str().as_encoded_bytes().to_vec();
            expected_cursor.push(0);
            eprintln!(
                "Reading cursor argument record {}",
                root.join("home/cursor").display()
            );
            ensure!(
                fs::read(root.join("home/cursor"))? == expected_cursor,
                "Cursor fallback reused stale marks"
            );
            session.terminal.write_all(b"gg")?;
            session.shell_command("printf '%s' \"$#\" > \"$HOME/parent-count\"; for arg do printf '%s\\0' \"$arg\"; done > \"$HOME/parent-args\"")?;
            eprintln!(
                "Reading parent-entry argument records in {}",
                root.join("home").display()
            );
            ensure!(
                fs::read(root.join("home/parent-count"))? == b"0"
                    && fs::read(root.join("home/parent-args"))?.is_empty(),
                "Parent entry was passed as a file"
            );
            session.terminal.write_all(b"/directory\r")?;
            session.shell_command("cd -- $1; printf '%s\\0' $1 > \"$HOME/directory-arg\"")?;
            session.finish()?;
            let logical_directory = root.join("directory space");
            let mut expected_directory_arg =
                logical_directory.as_os_str().as_encoded_bytes().to_vec();
            expected_directory_arg.push(0);
            eprintln!(
                "Reading shell directory argument {} and cwd {}",
                root.join("home/directory-arg").display(),
                marker.display()
            );
            ensure!(
                fs::read(root.join("home/directory-arg"))? == expected_directory_arg,
                "Logical path was lost or changed after cd"
            );
            ensure!(
                fs::read(&marker)?
                    == format!("{}\n", real.join("directory space").display()).as_bytes(),
                "Argument-based cd did not update final shell cwd"
            );
            ensure!(
                fs::read(&keep)? == b"unselected negative control",
                "Shell commands modified unselected file"
            );
        }
        Ok(())
    })();
    eprintln!("Removing shell argument fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn extraction_confirmation_preserves_marks_and_detects_top_level_items() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-extract-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing extraction shortcut fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let input = root.join("input");
        let browser = root.join("browser");
        fs::create_dir_all(input.join("folder"))?;
        fs::create_dir(&browser)?;
        fs::write(input.join("folder/nested.txt"), b"nested payload")?;
        fs::write(input.join("loose.txt"), b"loose payload")?;
        fs::write(input.join(".hidden"), b"hidden top-level entry")?;
        let folder_archive = browser.join("alpha ' $(touch PWNED) 한글.tar.gz");
        let multiple_archive = browser.join("bravo archive.tar.gz");
        let keep = browser.join("keep.tar.gz");
        for (archive, members) in [
            (&folder_archive, vec!["folder"]),
            (&multiple_archive, vec!["loose.txt", ".hidden"]),
            (&keep, vec!["loose.txt"]),
        ] {
            eprintln!("Writing fixture archive {}", archive.display());
            ensure!(
                Command::new("tar")
                    .current_dir(&input)
                    .arg("-czf")
                    .arg(archive)
                    .args(members)
                    .status()?
                    .success(),
                "Failed to create independent archive fixture"
            );
        }
        let marker = root.join("cwd");
        let mut session = Session::launch("/bin/bash", &browser, &marker)?;
        session.terminal.write_all(b"/alpha\r /bravo\r /keep\r")?;
        for cancel in [
            b"\r".as_slice(),
            b"n\r",
            b"\x1b",
            b"yn\r",
            b"y\x1b",
            b"hh\r",
            b"ll\r",
            b"hl\r",
        ] {
            let start = session.output.len();
            session.terminal.write_all(b"x")?;
            session.wait_for(start, b"Extract confirmation")?;
            ensure!(
                session.screen.screen().contents().contains("Extract into:"),
                "Confirmation did not distinguish inputs from the output directory"
            );
            let start = session.output.len();
            session.terminal.write_all(cancel)?;
            session.wait_for(start, b"[NORMAL]")?;
            session.wait_for(start, b"Extraction cancelled")?;
            ensure!(
                !browser.join("folder").exists() && !browser.join("bravo archive").exists(),
                "Cancelled confirmation extracted data"
            );
        }
        let start = session.output.len();
        session.terminal.write_all(b"xl")?;
        session.wait_for(start, b"Extract confirmation")?;
        ensure!(
            !browser.join("folder").exists(),
            "Selecting Yes started extraction"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Extraction complete")?;
        session.wait_for(start, b"bravo archive")?;
        ensure!(
            session.screen.screen().contents().contains("2 marked"),
            "Extraction cleared marks"
        );
        eprintln!("Reading extracted payloads in {}", browser.display());
        ensure!(
            fs::read(browser.join("folder/nested.txt"))? == b"nested payload"
                && fs::read(browser.join("bravo archive/loose.txt"))? == b"loose payload"
                && fs::read(browser.join("bravo archive/.hidden"))? == b"hidden top-level entry",
            "Extraction did not preserve members and automatic folder placement"
        );
        ensure!(
            !browser.join("loose.txt").exists()
                && !browser.join("PWNED").exists()
                && !browser.join("alpha ' $(touch PWNED) 한글").exists()
                && !browser.join("keep").exists(),
            "Extraction processed unselected data, evaluated a filename, or added a redundant folder"
        );
        for archive in [&folder_archive, &multiple_archive, &keep] {
            ensure!(
                archive.is_file(),
                "Source archive was removed: {}",
                archive.display()
            );
        }
        let start = session.output.len();
        session.terminal.write_all(b"xy\r")?;
        session.wait_for(start, b"Archive operation failed")?;
        ensure!(
            fs::read(browser.join("folder/nested.txt"))? == b"nested payload",
            "Conflicting extraction changed existing files"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        ensure!(
            fs::read_to_string(&marker)? == format!("{}\n", browser.display()),
            "Extraction changed cwd"
        );
        Ok(())
    })();
    eprintln!("Removing extraction shortcut fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn extract_shortcut_alerts_for_missing_unzip_and_does_not_run_in_other_modes() -> Result<()> {
    use std::os::unix::fs::symlink;
    let root = test_temp_dir()?.join(format!(
        "vd-no-unzip-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing missing unzip fixtures {}", root.display());
    fs::create_dir(&root)?;
    let result = (|| -> Result<()> {
        let bin = root.join("bin");
        fs::create_dir(&bin)?;
        // Keep shell-wrapper utilities, deliberately exclude every real unzip.
        symlink("/usr/bin/mktemp", bin.join("mktemp"))?;
        symlink("/usr/bin/rm", bin.join("rm"))?;
        let source = root.join("archive.zip");
        fs::write(&source, b"unchanged archive")?;
        let marker = root.join("cwd");
        let mut session = Session::launch_with_path("/bin/bash", &root, &marker, bin.as_os_str())?;
        let start = session.output.len();
        session.terminal.write_all(b"/x")?;
        session.wait_for(start, b"[SEARCH]")?;
        session.wait_for(start, b"No match: x")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("Archive operation failed"),
            "Search x triggered extraction"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"!EXTRACT_MODE_TEXT_x")?;
        session.wait_for(start, b"[SHELL]")?;
        session.wait_for(start, b"EXTRACT_MODE_TEXT_x")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("Archive operation failed"),
            "Shell input x triggered extraction"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.terminal.write_all(b"/archive\rc")?;
        session.wait_for(0, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        let start = session.output.len();
        session.terminal.write_all(b"x")?;
        session.wait_for(start, b"File actions are disabled")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"ggx")?;
        session.wait_for(start, b"Select an archive file")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("Archive operation failed"),
            "Parent entry was sent to unzip"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.terminal.write_all(b"/archive\r")?;
        let start = session.output.len();
        session.terminal.write_all(b"x")?;
        session.wait_for(start, b"Extract confirmation")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("Archive operation failed"),
            "unzip was invoked before approval"
        );
        let start = session.output.len();
        session.terminal.write_all(b"y\r")?;
        session.wait_for(start, b"Archive operation failed")?;
        session.wait_for(start, b"Install unzip")?;
        ensure!(
            !session.output[start..]
                .windows(b"Press Enter to return".len())
                .any(|w| w == b"Press Enter to return"),
            "Missing unzip waited for Enter"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.rename_current("renamed.zip")?;
        session.finish()?;
        eprintln!(
            "Reading unchanged archive {} and cwd {}",
            root.join("renamed.zip").display(),
            marker.display()
        );
        ensure!(
            fs::read(root.join("renamed.zip"))? == b"unchanged archive",
            "Missing unzip damaged source or cursor"
        );
        ensure!(
            fs::read(&marker)? == format!("{}\n", root.display()).as_bytes(),
            "Missing unzip changed cwd"
        );
        Ok(())
    })();
    eprintln!("Removing missing unzip fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn compression_dialog_selects_formats_previews_names_and_protects_existing_outputs() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vd-compress-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing compression dialog fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for (format_index, extension) in [".tar.zst", ".zip", ".tar.gz", ".7z"]
            .into_iter()
            .enumerate()
        {
            let root = fixture.join(format!("case-{format_index}.project"));
            fs::create_dir_all(root.join("folder.name"))?;
            let source = root.join("source.tar.gz");
            fs::write(&source, b"source payload")?;
            fs::write(root.join("keep.txt"), b"negative control")?;
            let marker = fixture.join(format!("cwd-{format_index}"));
            let mut session = Session::launch("/bin/bash", &root, &marker)?;
            session.terminal.write_all(b"/source\rC")?;
            session.wait_for(0, b"[COMPRESS]")?;
            ensure!(
                session
                    .screen
                    .screen()
                    .contents()
                    .contains("source.tar.tar.zst"),
                "Single-file stem suggestion is wrong"
            );
            let screen = session.screen.screen().contents();
            let format_line = screen
                .lines()
                .find(|line| line.contains("Format:"))
                .context("Format selection missing")?;
            let extensions: Vec<_> = format_line
                .split_whitespace()
                .filter(|word| word.starts_with('.'))
                .collect();
            ensure!(
                extensions == [".tar.zst", ".zip", ".tar.gz", ".7z", ".gz"],
                "Unexpected archive formats: {extensions:?}"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"Compression cancelled")?;
            ensure!(
                !root.join("source.tar.tar.zst").exists(),
                "Esc published output"
            );
            session.terminal.write_all(b"/folder\rC")?;
            session.wait_for(session.output.len().saturating_sub(1), b"[COMPRESS]")?;
            ensure!(
                session
                    .screen
                    .screen()
                    .contents()
                    .contains("folder.tar.zst"),
                "Folder stem suggestion is wrong"
            );
            let start = session.output.len();
            // Format -> Name -> Format -> Name -> OK; arrows choose Cancel/OK/Cancel.
            session
                .terminal
                .write_all(b"\x1b[B\x1b[A\x1b[B\x1b[B\x1b[C\x1b[D\x1b[C\r")?;
            session.wait_for(start, b"Compression cancelled")?;
            ensure!(
                !root.join("folder.tar.zst").exists(),
                "Cancel button published output"
            );
            session
                .terminal
                .write_all(b"/source\r /folder\r /keep\rC")?;
            session.wait_for(session.output.len().saturating_sub(1), b"[COMPRESS]")?;
            ensure!(
                session
                    .screen
                    .screen()
                    .contents()
                    .contains(&format!("case-{format_index}.tar.zst")),
                "Multiple-source CWD stem suggestion is wrong"
            );
            for _ in 0..format_index {
                session.terminal.write_all(b"\x1b[C")?;
            }
            session.terminal.write_all(if format_index % 2 == 0 {
                b"\x1b[B\x15archive output"
            } else {
                b"\t\x15archive output"
            })?;
            let destination = root.join(format!("archive output{extension}"));
            session.wait_for(
                session.output.len().saturating_sub(1),
                format!("archive output{extension}").as_bytes(),
            )?;
            eprintln!(
                "Writing existing output negative control {}",
                destination.display()
            );
            fs::write(&destination, b"EXISTING")?;
            let start = session.output.len();
            session.terminal.write_all(b"\r")?;
            session.wait_for(start, b"Destination already exists")?;
            ensure!(
                session.screen.screen().contents().contains("2 marked"),
                "Rejected compression cleared marks"
            );
            eprintln!("Reading protected output {}", destination.display());
            ensure!(
                fs::read(&destination)? == b"EXISTING",
                "Existing archive was overwritten"
            );
            fs::remove_file(&destination)?;
            let start = session.output.len();
            session.terminal.write_all(if format_index % 2 == 0 {
                b"\x1b[B\r"
            } else {
                b"\t\r"
            })?; // Name -> OK -> start
            session.wait_for(start, b"Created archive:")?;
            ensure!(
                session.screen.screen().contents().contains("0 marked"),
                "Successful compression left marks selected"
            );
            eprintln!(
                "Reading output {} and untouched source {}",
                destination.display(),
                source.display()
            );
            ensure!(
                destination.metadata()?.len() > 0 && fs::read(&source)? == b"source payload",
                "Compression output/source check failed"
            );
            ensure!(
                fs::read(root.join("keep.txt"))? == b"negative control",
                "Compression changed unselected file"
            );
            session.finish()?;
        }
        Ok(())
    })();
    eprintln!("Removing compression dialog fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn compression_failures_preserve_sources_and_clean_working_folders() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = test_temp_dir()?.join(format!(
        "vd-compress-errors-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing compression failure fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for case in ["missing", "cancelled", "empty"] {
            let root = fixture.join(case);
            let bin = root.join("bin");
            fs::create_dir_all(&bin)?;
            symlink("/usr/bin/mktemp", bin.join("mktemp"))?;
            symlink("/usr/bin/rm", bin.join("rm"))?;
            if case != "missing" {
                let tar = bin.join("tar");
                eprintln!("Writing controlled compressor {}", tar.display());
                fs::write(
                    &tar,
                    if case == "cancelled" {
                        "#!/bin/sh\nprintf partial > \"$3\"\nexit 9\n"
                    } else {
                        "#!/bin/sh\nexit 0\n"
                    },
                )?;
                fs::set_permissions(&tar, fs::Permissions::from_mode(0o700))?;
            }
            let source = root.join("source.txt");
            fs::write(&source, b"preserved source")?;
            let mut session = Session::launch_with_path(
                "/bin/bash",
                &root,
                &fixture.join(format!("cwd-{case}")),
                bin.as_os_str(),
            )?;
            let start = session.output.len();
            session.terminal.write_all(b"/CCCC_NEVER_MATCH")?;
            session.wait_for(start, b"No match: CCCC_NEVER_MATCH")?;
            ensure!(
                !session.screen.screen().contents().contains("[COMPRESS]"),
                "Search text invoked compression"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"Search cancelled")?;
            let start = session.output.len();
            session.terminal.write_all(b"!COMPRESSION_INPUT_C")?;
            session.wait_for(start, b"COMPRESSION_INPUT_C")?;
            ensure!(
                !session.screen.screen().contents().contains("[COMPRESS]"),
                "Input text invoked compression"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            let start = session.output.len();
            session.terminal.write_all(b"/source\rC\r")?;
            session.wait_for(start, b"Archive operation failed")?;
            if case == "missing" {
                session.wait_for(start, b"Install tar")?;
            }
            if case == "cancelled" {
                ensure!(
                    session
                        .screen
                        .screen()
                        .contents()
                        .contains("exit status: 9"),
                    "Compressor failure was hidden"
                );
            }
            eprintln!("Reading preserved input and directory {}", root.display());
            ensure!(
                fs::read(&source)? == b"preserved source",
                "Failed compression changed source"
            );
            ensure!(
                !root.join("source.tar.zst").exists(),
                "Failed compression published output"
            );
            for entry in fs::read_dir(&root)? {
                ensure!(
                    !entry?
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".vimdir-compress-"),
                    "Failed compression left a working folder"
                );
            }
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.finish()?;
        }
        Ok(())
    })();
    eprintln!(
        "Removing compression failure fixtures {}",
        fixture.display()
    );
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn archive_round_trips_preserve_contents_in_all_five_formats() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vd-roundtrip-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing real archive fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let root = fixture.join("inputs");
        fs::create_dir_all(root.join("folder"))?;
        let expected = [
            ("file space.txt", b"top-level payload\n".as_slice()),
            ("folder/nested.txt", b"nested payload\n".as_slice()),
        ];
        for (member, bytes) in expected {
            eprintln!("Writing input {}", root.join(member).display());
            fs::write(root.join(member), bytes)?;
        }
        fs::write(root.join("keep.txt"), b"unselected negative control")?;
        let search_path = std::env::var_os("PATH").context("PATH missing")?;
        let config = fixture.join("config");
        for (index, extension) in [".tar.zst", ".zip", ".tar.gz", ".7z", ".gz"]
            .into_iter()
            .enumerate()
        {
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &fixture.join(format!("cwd-{index}")),
                &search_path,
                &[
                    ("DISPLAY", std::ffi::OsStr::new("")),
                    ("WAYLAND_DISPLAY", std::ffi::OsStr::new("")),
                    ("XDG_CONFIG_HOME", config.as_os_str()),
                ],
            )?;
            let start = session.output.len();
            // Fresh sessions start unmarked; keep.txt is deliberately never selected.
            session.terminal.write_all(b"/file space\r /folder\r C")?;
            if extension == ".gz" {
                let start = session.output.len();
                session.terminal.write_all(b"\x1b[D\r")?;
                session.wait_for(start, b"Use .tar.gz for multiple files or folders")?;
                ensure!(
                    !root.join("inputs.gz").exists(),
                    "Multiple files produced .gz"
                );
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x01/folder\rC\x1b[D\r")?;
                session.wait_for(start, b"Archive operation failed")?;
                session.wait_for(start, b"Use .tar.gz for multiple files or folders")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
                session.terminal.write_all(b"/file space\rC")?;
            }
            for _ in 0..index {
                session.terminal.write_all(b"\x1b[C")?;
            }
            session
                .terminal
                .write_all(format!("\t\x15result-{index}\r").as_bytes())?;
            session.wait_for(
                start,
                format!(
                    "Created archive: {}/result-{index}{extension}",
                    root.display()
                )
                .as_bytes(),
            )?;
            let archive = root.join(format!("result-{index}{extension}"));
            eprintln!(
                "Reading archive members independently {}",
                archive.display()
            );
            if extension != ".gz" {
                let mut listing = if extension.starts_with(".tar") {
                    let mut command = Command::new("tar");
                    command.arg("-tf").arg(&archive);
                    command
                } else {
                    let mut command = Command::new("7z");
                    command.args(["l", "-slt"]).arg(&archive);
                    command
                };
                let output = listing.output()?;
                ensure!(
                    output.status.success(),
                    "Cannot list {}: {:?}",
                    archive.display(),
                    output
                );
                ensure!(
                    !String::from_utf8_lossy(&output.stdout).contains("keep.txt"),
                    "Unselected file was archived"
                );
                for (member, bytes) in expected {
                    let mut reader = if extension.starts_with(".tar") {
                        let mut command = Command::new("tar");
                        command.arg("-xOf").arg(&archive).arg(member);
                        command
                    } else {
                        let mut command = Command::new("7z");
                        command.args(["x", "-so"]).arg(&archive).arg(member);
                        command
                    };
                    let output = reader.output()?;
                    ensure!(
                        output.status.success() && output.stdout == bytes,
                        "Archive member {member} has incorrect content: {output:?}"
                    );
                    eprintln!("Reading untouched source {}", root.join(member).display());
                    ensure!(
                        fs::read(root.join(member))? == bytes,
                        "Compression changed source"
                    );
                }
            } else {
                let output = Command::new("gzip")
                    .args(["-dc", "--"])
                    .arg(&archive)
                    .output()?;
                ensure!(
                    output.status.success() && output.stdout == expected[0].1,
                    "Gzip member did not match source"
                );
            }
            ensure!(
                fs::read(root.join("keep.txt"))? == b"unselected negative control",
                "Compression changed unselected file"
            );
            session.finish()?;

            let extraction = fixture.join(format!("extraction-{index}"));
            eprintln!("Writing extraction fixture {}", extraction.display());
            fs::create_dir(&extraction)?;
            let archive_name = if extension == ".zip" {
                "roundtrip [1]*.zip".to_owned()
            } else {
                format!("roundtrip{extension}")
            };
            fs::rename(&archive, extraction.join(&archive_name))?;
            if extension == ".zip" {
                fs::write(
                    extraction.join("roundtrip 1-neighbor.zip"),
                    b"unselected ZIP negative control",
                )?;
            }
            let mut session = Session::launch(
                "/bin/bash",
                &extraction,
                &fixture.join(format!("extract-cwd-{index}")),
            )?;
            let start = session.output.len();
            session.terminal.write_all(if extension == ".zip" {
                b"/roundtrip [\rxy\r"
            } else {
                b"/roundtrip\rxy\r"
            })?;
            session.wait_for(start, b"Extraction complete")?;
            let output = extraction.join(archive_name.trim_end_matches(extension));
            eprintln!("Reading extracted output {}", output.display());
            if extension == ".gz" {
                ensure!(
                    fs::read(&output)? == expected[0].1,
                    "Incorrect decompressed output"
                );
            } else {
                for (member, bytes) in expected {
                    ensure!(
                        fs::read(output.join(member))? == bytes,
                        "Incorrect extracted member {member}"
                    );
                }
                ensure!(
                    !output.join("keep.txt").exists(),
                    "Extraction included unselected content"
                );
            }
            ensure!(
                !extraction.join("file space.txt").exists(),
                "Multi-entry archive extracted beside its container"
            );
            session.finish()?;
        }
        Ok(())
    })();
    eprintln!("Removing real archive fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_archives_preserve_payloads_and_automatic_folders() -> Result<()> {
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("archive-local");
    let remote = fixture.join("archive-remote");
    let input = fixture.join("archive-input");
    eprintln!(
        "Writing archive fixtures in {}, {}, and {}",
        local.display(),
        remote.display(),
        input.display()
    );
    fs::create_dir_all(local.join("home"))?;
    fs::create_dir(&remote)?;
    fs::create_dir_all(input.join("wrapped"))?;
    fs::write(remote.join("one ' $.txt"), b"first remote payload")?;
    fs::write(remote.join("two.txt"), b"second remote payload")?;
    fs::write(remote.join("keep.txt"), b"unselected remote payload")?;
    fs::write(input.join("wrapped/nested.txt"), b"nested remote payload")?;
    ensure!(
        Command::new("tar")
            .current_dir(&input)
            .arg("-czf")
            .arg(remote.join("single-folder.tar.gz"))
            .arg("wrapped")
            .status()?
            .success(),
        "Failed to create single-folder archive fixture"
    );
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &local.join("cwd"),
        &path,
        &[
            ("DISPLAY", std::ffi::OsStr::new("")),
            ("WAYLAND_DISPLAY", std::ffi::OsStr::new("")),
        ],
    )?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"two.txt")?;

    let start = session.output.len();
    session
        .terminal
        .write_all(b"/one\r /two\r /keep\rC\x1b[D\r")?;
    session.wait_for(start, b"Use .tar.gz for multiple files or folders")?;
    ensure!(
        !remote.join("archive-remote.gz").exists(),
        "Multiple remote inputs produced gzip"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[D\x1b[D\t\x15bundle\r")?;
    session.wait_for(start, b"bundle.tar.gz")?;
    session.wait_for(start, b"Created archive:")?;
    ensure!(
        session.screen.screen().contents().contains("0 marked"),
        "Successful remote compression left marks selected"
    );
    let bundle = remote.join("bundle.tar.gz");
    eprintln!("Reading remote archive members {}", bundle.display());
    let members = Command::new("tar").arg("-tf").arg(&bundle).output()?;
    ensure!(
        members.status.success() && members.stdout == b"one ' $.txt\ntwo.txt\n",
        "Wrong remote archive members: {members:?}"
    );
    let start = session.output.len();
    session.terminal.write_all(b"/bundle\rxy\r")?;
    session.wait_for(start, b"Extraction complete")?;
    eprintln!("Reading extracted remote files in {}", remote.display());
    ensure!(
        fs::read(remote.join("bundle/one ' $.txt"))? == b"first remote payload",
        "Incorrect remote tar.gz output"
    );
    ensure!(
        fs::read(remote.join("bundle/two.txt"))? == b"second remote payload",
        "Incorrect second remote tar.gz output"
    );
    ensure!(
        !remote.join("bundle/keep.txt").exists(),
        "Remote archive included unselected input"
    );

    let start = session.output.len();
    session.terminal.write_all(b"/single-folder\rxy\r")?;
    session.wait_for(start, b"Extraction complete")?;
    ensure!(
        fs::read(remote.join("wrapped/nested.txt"))? == b"nested remote payload",
        "Remote single folder extracted to the wrong place"
    );
    ensure!(
        !remote.join("single-folder").exists(),
        "Remote extraction added a second wrapper"
    );

    let start = session.output.len();
    session
        .terminal
        .write_all(b"/one\rC\x1b[D\t\x15raw ' $HOME\r")?;
    session.wait_for(start, b"Created archive:")?;
    let gzip = remote.join("raw ' $HOME.gz");
    eprintln!("Reading remote gzip archive {}", gzip.display());
    let payload = Command::new("gzip")
        .args(["-dc", "--"])
        .arg(&gzip)
        .output()?;
    ensure!(
        payload.status.success() && payload.stdout == b"first remote payload",
        "Wrong remote gzip payload"
    );
    let start = session.output.len();
    session.terminal.write_all(b"/raw\rxy\r")?;
    session.wait_for(start, b"Extraction complete")?;
    ensure!(
        fs::read(remote.join("raw ' $HOME"))? == b"first remote payload",
        "Incorrect remote gzip extraction"
    );

    ensure!(
        fs::read(remote.join("keep.txt"))? == b"unselected remote payload"
            && fs::read(remote.join("one ' $.txt"))? == b"first remote payload"
            && fs::read_dir(&local)?.all(|entry| entry
                .is_ok_and(|entry| !entry.file_name().to_string_lossy().ends_with(".gz"))),
        "Archive operation modified unselected data, a source, or the local pane"
    );
    ensure!(
        fs::read_dir(&remote)?.all(|entry| entry
            .is_ok_and(|entry| !entry.file_name().to_string_lossy().starts_with(".vimdir-"))),
        "Remote archive operation left staging directories"
    );
    session.finish()
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_copy_overwrite_choices_apply_to_the_current_transfer() -> Result<()> {
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let names = ["01.txt", "02.txt", "03.txt", "04.txt", "05-new.txt"];
    let existing = b"existing destination contents";
    for (label, download, prompts, replaced) in [
        (
            "upload",
            false,
            &[
                ("01.txt", b"y\r".as_slice()),
                ("02.txt", b"\r".as_slice()), // Enter uses the default No.
                ("03.txt", b"a\r".as_slice()),
            ][..],
            [true, false, true, true, true],
        ),
        (
            "download",
            true,
            &[("01.txt", b"y\r".as_slice()), ("02.txt", b"0\r".as_slice())][..],
            [true, false, false, false, true],
        ),
    ] {
        let local = fixture.join(format!("overwrite-{label}-local"));
        let remote = fixture.join(format!("overwrite-{label}-remote"));
        eprintln!(
            "Writing SFTP copy fixtures {} and {}",
            local.display(),
            remote.display()
        );
        fs::create_dir_all(&local)?;
        fs::create_dir_all(&remote)?;
        let (source, target) = if download {
            (&remote, &local)
        } else {
            (&local, &remote)
        };
        for (index, name) in names.iter().enumerate() {
            fs::write(source.join(name), name.as_bytes())?;
            if index < names.len() - 1 {
                fs::write(target.join(name), existing)?;
            }
        }
        fs::write(target.join("untouched.txt"), b"unrelated destination file")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &local,
            &local.join("cwd"),
            &path,
            &[(
                "XDG_STATE_HOME",
                fixture.join("overwrite-state").as_os_str(),
            )],
        )?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
        let remote_listing_marker: &[u8] = if download {
            b"05-new.txt"
        } else {
            b"untouched.txt"
        };
        session.wait_for(start, remote_listing_marker)?;
        if !download {
            session.terminal.write_all(b"\t")?;
        }
        let mut start = session.output.len();
        session.terminal.write_all(b"\x01c\ry\r")?;
        session.wait_for(start, b"Over write file")?;
        for (name, keys) in prompts {
            session.wait_for(start, format!("Over write file {name}?").as_bytes())?;
            eprintln!(
                "Reading destination before approval {}",
                target.join(name).display()
            );
            ensure!(
                fs::read(target.join(name))? == existing,
                "Conflict changed before approval"
            );
            if *name == "01.txt" {
                for button in ["[ Yes ]", "[ No ]", "[ All ]", "[ None ]"] {
                    session.wait_for(start, button.as_bytes())?;
                }
            }
            start = session.output.len();
            session.terminal.write_all(keys)?;
        }
        session.wait_remote_complete(start)?;
        eprintln!(
            "Reading SFTP copy results {} and {}",
            source.display(),
            target.display()
        );
        for (name, replaced) in names.into_iter().zip(replaced) {
            let expected = if replaced { name.as_bytes() } else { existing };
            ensure!(
                fs::read(target.join(name))? == expected,
                "Unexpected {label} result for {name}"
            );
            ensure!(
                fs::read(source.join(name))? == name.as_bytes(),
                "{label} changed source {name}"
            );
        }
        ensure!(
            fs::read(target.join("untouched.txt"))? == b"unrelated destination file",
            "Copy modified an unrelated file"
        );
        for entry in fs::read_dir(target)? {
            ensure!(
                !entry?
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b".vimdir-copy-"),
                "Copy left staging behind"
            );
        }
        session.finish()?;
    }
    Ok(())
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_round_trip_sync_and_mutations() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = match std::env::var("VIMDIR_SFTP_TEST_HOST") {
        Ok(host) => host,
        Err(std::env::VarError::NotPresent) => "vimdir-e2e".into(),
        Err(error) => return Err(error.into()),
    };
    let local = fixture.join("local");
    let remote = fixture.join("remote space");
    eprintln!(
        "Writing local/remote SFTP fixtures {} and {}",
        local.display(),
        remote.display()
    );
    fs::create_dir_all(local.join("folder-upload"))?;
    fs::create_dir_all(remote.join("doomed"))?;
    fs::create_dir(local.join("sync-local"))?;
    fs::create_dir(remote.join("sync-remote [x]*"))?;
    let payload: Vec<_> = (0..180_000).map(|index| (index % 251) as u8).collect();
    let upload = local.join("upload space 한글.txt");
    let download = remote.join("download ' $.txt");
    fs::write(&upload, &payload)?;
    fs::write(&download, b"remote payload")?;
    fs::write(local.join("keep.txt"), b"unselected local")?;
    fs::write(remote.join("keep-remote.txt"), b"unselected remote")?;
    fs::write(local.join("folder-upload/nested.txt"), b"nested payload")?;
    symlink("../keep.txt", local.join("folder-upload/link"))?;
    fs::write(remote.join("mutate.txt"), b"mutation payload")?;
    fs::write(remote.join("doomed/file"), b"delete this")?;
    symlink(local.join("keep.txt"), remote.join("doomed/outside-link"))?;
    fs::write(local.join("sync-local/fresh.txt"), b"rsync fresh")?;
    fs::set_permissions(
        local.join("sync-local/fresh.txt"),
        fs::Permissions::from_mode(0o640),
    )?;
    fs::write(local.join("sync-local/newer.txt"), b"older source")?;
    fs::File::open(local.join("sync-local/newer.txt"))?
        .set_modified(UNIX_EPOCH + Duration::from_secs(100))?;
    fs::write(
        remote.join("sync-remote [x]*/newer.txt"),
        b"newer destination",
    )?;
    fs::File::open(remote.join("sync-remote [x]*/newer.txt"))?
        .set_modified(UNIX_EPOCH + Duration::from_secs(200))?;
    fs::write(
        remote.join("sync-remote [x]*/remote-extra.txt"),
        b"delete only when checked",
    )?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let marker = fixture.join("shell-cwd");
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &marker,
        &path,
        &[("NO_COLOR", std::ffi::OsStr::new(""))],
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"c")?;
    session.wait_for(start, b"Copy to directory")?;
    let local_dialog_background = session.colors_for("Copy to directory")?.1;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"s")?;
    session.wait_for(start, b"SFTP: SSH alias")?;
    session
        .terminal
        .write_all(format!("{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"keep-remote.txt")?;
    // Mark a remote file first. Local focus/marks must still choose uploads.
    let start = session.output.len();
    session
        .terminal
        .write_all(b"/download\r \t/upload space\r /folder-upload\r /keep\rc\r")?;
    session.wait_for(start, b"Copy confirmation")?;
    session.wait_for(start, b"Copy 2 entries?")?;
    session.wait_for(start, "Local → Remote".as_bytes())?;
    session.wait_for(start, b"[ No ]")?;
    let remote_background = session
        .colors_for("Existing regular files require overwrite confirmation.")?
        .1;
    let remote_focus = session.colors_for("[ No ]")?;
    ensure!(
        remote_background != local_dialog_background,
        "Remote copy reused the local dialog palette: remote={remote_background:?}, local={local_dialog_background:?}\n{}",
        session.screen.screen().contents()
    );
    ensure!(
        remote_focus.1 != remote_background && remote_focus != session.colors_for("[ Yes ]")?,
        "Copy confirmation lacks a highlighted default No button"
    );
    ensure!(
        session.colors_for("Copy 2 entries?")?.0 != session.colors_for("Source:")?.0,
        "Copy direction lacks an accent color"
    );
    ensure!(
        !remote.join("upload space 한글.txt").exists(),
        "Copy ran before approval"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\r")?;
    session.wait_for(start, b"Copy cancelled")?;
    ensure!(
        !remote.join("folder-upload").exists(),
        "Cancelled copy wrote a folder"
    );
    let start = session.output.len();
    session.terminal.write_all(b"c\ry\r")?;
    session.wait_remote_complete(start)?;
    eprintln!("Reading uploaded payloads in {}", remote.display());
    ensure!(
        fs::read(remote.join("upload space 한글.txt"))? == payload,
        "Upload was truncated/corrupted"
    );
    ensure!(
        fs::read(remote.join("folder-upload/nested.txt"))? == b"nested payload",
        "Folder copy omitted contents"
    );
    ensure!(
        fs::read_link(remote.join("folder-upload/link"))? == Path::new("../keep.txt"),
        "Upload followed symlink"
    );
    ensure!(
        !remote.join("keep.txt").exists(),
        "Copy included unselected local entry"
    );
    // The existing folder still cannot be replaced or merged.
    let start = session.output.len();
    session.terminal.write_all(b"c\ry\r")?;
    session.wait_for(start, b"Remote operation failed")?;
    ensure!(
        fs::read(remote.join("upload space 한글.txt"))? == payload && fs::read(&upload)? == payload,
        "Failed copy overwrote/lost payload"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\t/keep-remote\rc\r")?;
    session.wait_for(start, b"Copy 1 entries?")?;
    session.wait_for(start, "Remote → Local".as_bytes())?;
    session.terminal.write_all(b"y\r")?;
    session.wait_remote_complete(start)?;
    eprintln!("Reading downloaded file in {}", local.display());
    ensure!(
        fs::read(local.join("download ' $.txt"))? == b"remote payload",
        "Download ignored remote marks"
    );
    ensure!(
        !local.join("keep-remote.txt").exists(),
        "Download used cursor instead of marked file"
    );
    let start = session.output.len();
    session.terminal.write_all(b"/mutate\rr\x15renamed.txt\r")?;
    session.wait_remote_complete(start)?;
    ensure!(
        fs::read(remote.join("renamed.txt"))? == b"mutation payload"
            && !remote.join("mutate.txt").exists(),
        "Remote rename failed"
    );
    let start = session.output.len();
    session
        .terminal
        .write_all(b"/renamed\rr\x15keep-remote.txt\r")?;
    session.wait_for(start, b"Remote operation failed")?;
    ensure!(
        fs::read(remote.join("keep-remote.txt"))? == b"unselected remote"
            && remote.join("renamed.txt").exists(),
        "Remote rename replaced existing entry"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b":mkdir 'move dest'\r")?;
    session.wait_remote_complete(start)?;
    let start = session.output.len();
    session.terminal.write_all(b"\x01/renamed\rM")?;
    session.wait_for(start, b"[INPUT]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x15move dest\r")?;
    session.wait_remote_complete(start)?;
    ensure!(
        fs::read(remote.join("move dest/renamed.txt"))? == b"mutation payload",
        "Remote move failed"
    );
    let start = session.output.len();
    session.terminal.write_all(b"/doomed\rd")?;
    session.wait_for(start, b"Remote trash is unavailable")?;
    ensure!(
        remote.join("doomed/file").exists(),
        "Trash silently became permanent deletion"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"Dy\r")?;
    session.wait_remote_complete(start)?;
    ensure!(
        !remote.join("doomed").exists() && fs::read(local.join("keep.txt"))? == b"unselected local",
        "Remote delete followed a symlink"
    );
    let start = session.output.len();
    session
        .terminal
        .write_all(b"/sync-remote\r\t/sync-local\rR")?;
    session.wait_for(start, b"Rsync directory contents")?;
    for option in [
        b"[x] -a".as_slice(),
        b"[x] -u",
        b"[x] -z",
        b"[ ] --delete-delay",
    ] {
        session.wait_for(start, option)?;
    }
    session.wait_for(start, "Local → Remote".as_bytes())?;
    session.wait_for(start, b"[ Cancel ]")?;
    ensure!(
        session.colors_for("Archive:")?.1 == remote_background,
        "Remote dialogs do not share a consistent palette"
    );
    ensure!(
        session.colors_for("[ Cancel ]")? == remote_focus,
        "Rsync's default Cancel lacks the remote focus styling"
    );
    ensure!(
        session.colors_for("[x] -a")?.0 != session.colors_for("Archive:")?.0,
        "Rsync checkbox lacks an accent color"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\r")?; // Cancel is the initial choice.
    session.wait_for(start, b"[NORMAL]")?;
    ensure!(
        !remote.join("sync-remote [x]*/fresh.txt").exists(),
        "Rsync ran before confirmation"
    );
    let start = session.output.len();
    session.terminal.write_all(b"R\x1b[A\x1b[A\r")?; // Cancel -> Preview
    session.wait_for(start, b"Press Enter to return")?;
    ensure!(
        !remote.join("sync-remote [x]*/fresh.txt").exists()
            && remote.join("sync-remote [x]*/remote-extra.txt").exists(),
        "Preview modified destination"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\r")?;
    session.wait_for(start, b"Rsync preview complete")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[B\r")?;
    session.wait_active_status(start, "Rsync complete")?;
    eprintln!(
        "Reading synchronized directory {}",
        remote.join("sync-remote [x]*").display()
    );
    ensure!(
        fs::read(remote.join("sync-remote [x]*/fresh.txt"))? == b"rsync fresh",
        "Rsync upload failed"
    );
    ensure!(
        fs::metadata(remote.join("sync-remote [x]*/fresh.txt"))?
            .permissions()
            .mode()
            & 0o777
            == 0o640,
        "Archive mode did not preserve permissions"
    );
    ensure!(
        fs::read(remote.join("sync-remote [x]*/newer.txt"))? == b"newer destination",
        "Default -u overwrote a newer destination"
    );
    ensure!(
        remote.join("sync-remote [x]*/remote-extra.txt").exists(),
        "Default rsync deleted destination extras"
    );
    ensure!(
        !remote.join("sync-remote [x]*/sync-local").exists(),
        "Rsync added an unintended directory level"
    );
    let start = session.output.len();
    session
        .terminal
        .write_all(b"R\x1b[A\x1b[A\x1b[A \x1b[B\x1b[B\r")?;
    session.wait_active_status(start, "Rsync complete")?;
    ensure!(
        !remote.join("sync-remote [x]*/remote-extra.txt").exists(),
        "Checked deletion did not remove extra entry"
    );
    eprintln!(
        "Writing reverse-sync input {}",
        remote.join("sync-remote [x]*/pulled.txt").display()
    );
    fs::write(remote.join("sync-remote [x]*/pulled.txt"), b"reverse sync")?;
    let start = session.output.len();
    session.terminal.write_all(b"\tR")?; // Remote focus defaults to Download.
    session.wait_for(start, "Remote → Local".as_bytes())?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[B ")?;
    session.wait_for(start, "Local → Remote".as_bytes())?;
    let start = session.output.len();
    session.terminal.write_all(b" ")?;
    session.wait_for(start, "Remote → Local".as_bytes())?;
    session
        .terminal
        .write_all(b"\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\x1b[B\r")?;
    session.wait_active_status(start, "Rsync complete")?;
    ensure!(
        fs::read(local.join("sync-local/pulled.txt"))? == b"reverse sync",
        "Rsync reverse direction failed"
    );
    eprintln!(
        "Reading rsync local process cwd {}",
        fixture.join("rsync-cwd").display()
    );
    ensure!(
        fs::read(fixture.join("rsync-cwd"))? == format!("{}\n", local.display()).as_bytes(),
        "Remote-focus rsync used a remote path as the local process cwd"
    );
    ensure!(
        fs::read(local.join("keep.txt"))? == b"unselected local"
            && fs::read(remote.join("keep-remote.txt"))? == b"unselected remote",
        "Operations changed unrelated files"
    );
    // Cancel an actual asynchronous transfer, rather than only its confirmation.
    let start = session.output.len();
    session.terminal.write_all(b"\t")?;
    session.wait_for(start, format!("Path {}", local.display()).as_bytes())?;
    let cancel_tree = local.join("cancel-tree");
    eprintln!(
        "Writing transfer cancellation fixtures {}",
        cancel_tree.display()
    );
    fs::create_dir(&cancel_tree)?;
    for index in 0..128 {
        fs::write(cancel_tree.join(format!("file-{index}")), b"cancel payload")?;
    }
    // Refresh so the newly created source is available to the browser.
    let start = session.output.len();
    session.terminal.write_all(b"\x12")?;
    session.wait_for(start, b"cancel-tree")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(b"\x01/cancel-tree\rc\ry\r\x1b")?;
    session.wait_active_status(start, "Remote operation cancelled")?;
    ensure!(
        fs::read_dir(&cancel_tree)?.count() == 128
            && fs::read(cancel_tree.join("file-0"))? == b"cancel payload",
        "Cancellation lost a source"
    );

    let browse = remote.join("browse");
    let many = browse.join("many");
    eprintln!(
        "Writing remote navigation and capped-list fixtures {}",
        browse.display()
    );
    fs::create_dir_all(browse.join("child"))?;
    fs::create_dir(&many)?;
    fs::write(browse.join(".secret.txt"), b"hidden payload")?;
    for index in 0..5001 {
        fs::write(many.join(format!("entry-{index:04}")), b"")?;
    }
    // The localhost server's directory order is independently observed on disk.
    let beyond = fs::read_dir(&many)?
        .nth(5000)
        .context("Cap negative control needs an omitted entry")??
        .file_name();
    let start = session.output.len();
    session.terminal.write_all(b"\t\x12")?;
    session.wait_for(start, b"browse/")?;
    let start = session.output.len();
    session.terminal.write_all(b"/browse\r\r")?;
    session.wait_for(
        start,
        format!("Path {host}:{}", browse.display()).as_bytes(),
    )?;
    ensure!(
        !session.screen.screen().contents().contains(".secret.txt"),
        "Hidden files started enabled remotely"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x08")?;
    session.wait_for(start, b".secret.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"\t")?;
    session.wait_for(start, b"Hidden:off")?;
    let start = session.output.len();
    session.terminal.write_all(b"\t/child\r\r")?;
    session.wait_for(
        start,
        format!("Path {host}:{}", browse.join("child").display()).as_bytes(),
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"\x7f")?;
    session.wait_for(
        start,
        format!("Path {host}:{}  ", browse.display()).as_bytes(),
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"H")?;
    session.wait_for(
        start,
        format!("Path {host}:{}", browse.join("child").display()).as_bytes(),
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"L")?;
    session.wait_for(
        start,
        format!("Path {host}:{}  ", browse.display()).as_bytes(),
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"/many\r\rq")?;
    session.wait_for(start, b"Close remote?")?;
    session.terminal.write_all(b"\r")?; // Default No must work even while a listing is pending.
    // Navigation completion can replace the cancellation toast; the completed
    // remote listing is independent proof that No kept the connection open.
    session.wait_for(start, b"LIMIT 5000")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("/{}\r", beyond.to_string_lossy()).as_bytes())?;
    session.wait_for(start, b"Search results")?;
    session.wait_for(start, beyond.as_encoded_bytes())?;
    // Search beyond the cap must produce an actionable file, not just a status.
    let start = session.output.len();
    session.terminal.write_all(b"r")?;
    session.wait_for(start, b"[INPUT]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x15found-beyond-cap\r")?;
    session.wait_remote_complete(start)?;
    ensure!(
        many.join("found-beyond-cap").exists() && !many.join(&beyond).exists(),
        "Remote search did not reach omitted entry"
    );
    let start = session.output.len();
    session.terminal.write_all(b"s")?;
    session.wait_for(start, b"Close remote?")?;
    let start = session.output.len();
    session.terminal.write_all(b"y\r")?;
    session.wait_for(start, b"SFTP disconnected")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"keep-remote.txt")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(b"\t/keep.txt\r /keep.txt\r\t/keep-remote.txt\r /keep-remote.txt\r")?;
    session.wait_for(start, b"1 marked")?;
    for (index, open) in [b"q".as_slice(), b":q\r", b"s", b"\tq", b":q\r", b"s"]
        .into_iter()
        .enumerate()
    {
        let start = session.output.len();
        session.terminal.write_all(open)?;
        session.wait_for(start, b"Close remote?")?;
        session.wait_for(start, b"[ No ]")?;
        ensure!(
            session.colors_for("[ No ]")? == remote_focus,
            "Close-remote confirmation lacks default No styling"
        );
        let start = session.output.len();
        session
            .terminal
            .write_all(if index % 2 == 0 { b"\r" } else { b"\x1b" })?;
        session.wait_for(start, b"Remote close cancelled")?;
        ensure!(
            session.child.try_wait()?.is_none(),
            "Cancelled remote close exited vimdir"
        );
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .matches("1 marked")
                .count()
                == 3,
            "Cancelled remote close lost pane marks"
        );
        let expected = if index < 3 {
            remote.join("keep-remote.txt")
        } else {
            local.join("keep.txt")
        };
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"File information")?;
        session.wait_for(start, expected.to_string_lossy().as_bytes())?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
    }
    // Confirm q from local focus, then :q from remote focus. Both keep vimdir open.
    let start = session.output.len();
    session.terminal.write_all(b"qy\r")?;
    session.wait_for(start, b"SFTP disconnected")?;
    ensure!(
        session.screen.screen().contents().contains("1 marked"),
        "Remote close discarded local marks"
    );
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"keep-remote.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b":q\ry\r")?;
    session.wait_for(start, b"SFTP disconnected")?;
    ensure!(
        session.child.try_wait()?.is_none(),
        "Confirmed :q exited instead of returning locally"
    );
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"keep-remote.txt")?;
    session.finish()?; // Exit from remote focus still hands the local cwd to Bash.
    eprintln!("Reading shell cwd {}", marker.display());
    ensure!(
        fs::read(&marker)? == format!("{}\n", local.display()).as_bytes(),
        "Remote path leaked into local shell handoff"
    );
    Ok(())
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py after stopping its isolated SSH server"]
fn sftp_absent_server_fails_without_changing_files() -> Result<()> {
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use tests/sftp_e2e.py")?);
    let root = fixture.join("absent-local");
    eprintln!("Writing absent-server negative control {}", root.display());
    fs::create_dir(&root)?;
    fs::write(root.join("untouched"), b"negative control")?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let mut session =
        Session::launch_with_path("/bin/bash", &root, &fixture.join("absent-cwd"), &path)?;
    let start = session.output.len();
    session.terminal.write_all(b"svimdir-e2e\r")?;
    session.wait_for(start, b"Connection failed")?;
    ensure!(
        fs::read(root.join("untouched"))? == b"negative control",
        "Failed connection changed files"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    session.finish()?;
    Ok(())
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_previews_use_compressed_private_files_and_cleanup() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("preview-local");
    let remote = fixture.join("preview-remote");
    let bin = local.join("bin");
    let temporary = fixture.join("t");
    fs::create_dir(&temporary)?;
    eprintln!(
        "Writing preview fixtures {} and {}",
        local.display(),
        remote.display()
    );
    fs::create_dir_all(&bin)?;
    fs::create_dir(&remote)?;
    let name = "source ' $(touch PWNED) 한글.txt";
    let source = remote.join(name);
    fs::write(&source, b"remote preview ground truth\n")?;
    fs::write(remote.join("keep.txt"), b"negative control")?;
    let boundary = remote.join("boundary.bin");
    File::create(&boundary)?.set_len(10_000_000)?;
    let growing = remote.join("growing.bin");
    fs::write(&growing, b"initially small")?;
    for (program, text) in [
        (
            "pager",
            r#"#!/bin/sh
set -eu
printf '%s' "$1" > "$PREVIEW_TEST_ROOT/cache-path"
cat -- "$1" > "$PREVIEW_TEST_ROOT/payload"
pwd -P > "$PREVIEW_TEST_ROOT/viewer-cwd"
printf 'REMOTE_PAGER_READY\n'
IFS= read -r response
"#
            .to_string(),
        ),
        (
            "gzip",
            r#"#!/bin/sh
if [ -f "$PREVIEW_TEST_ROOT/missing-local" ]; then
    printf 'gzip unavailable locally\n' >&2
    exit 127
fi
exec /usr/bin/gzip "$@"
"#
            .to_string(),
        ),
        (
            "ssh",
            format!(
                r#"#!/bin/sh
for argument do
    case "$argument" in
        "gzip -c -- "*)
            printf 'download\n' >> "$PREVIEW_TEST_ROOT/downloads"
            if [ -f "$PREVIEW_TEST_ROOT/slow" ]; then
                printf ready > "$PREVIEW_TEST_ROOT/started"
                exec /bin/sleep 30
            fi
            if [ -f "$PREVIEW_TEST_ROOT/missing-remote" ]; then
                printf 'gzip unavailable remotely\n' >&2
                exit 127
            fi
            ;;
    esac
done
exec {} "$@"
"#,
                shlex::try_quote(fixture.join("bin/ssh").to_str().unwrap())?
            ),
        ),
    ] {
        fs::write(bin.join(program), text)?;
        fs::set_permissions(bin.join(program), fs::Permissions::from_mode(0o700))?;
    }
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(
        &std::env::var_os("PATH").context("PATH missing")?,
    )))?;
    let marker = fixture.join("preview-shell-cwd");
    let pager = bin.join("pager");
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &marker,
        &path,
        &[
            ("TMPDIR", temporary.as_os_str()),
            ("PAGER", pager.as_os_str()),
            ("PREVIEW_TEST_ROOT", local.as_os_str()),
        ],
    )?;
    let start = session.output.len();
    session.terminal.write_all(b"s")?;
    session.wait_for(start, b"SFTP: SSH alias")?;
    session
        .terminal
        .write_all(format!("{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"boundary.bin")?;
    let select = |session: &mut Session, query: &str| -> Result<()> {
        let start = session.output.len();
        session
            .terminal
            .write_all(format!("/{query}\r").as_bytes())?;
        session.wait_for(start, b"[NORMAL]")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            session.pump()?;
            let screen = session.screen.screen().contents();
            if !screen.contains("reading dir") && screen.contains(query) {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "Remote search did not finish: {screen}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    select(&mut session, "source")?;
    session.terminal.write_all(b" ")?;
    session.wait_for(0, b"1 marked")?;
    for key in [b"\x1bOR".as_slice(), b"\r"] {
        let start = session.output.len();
        session.terminal.write_all(key)?;
        session.wait_for(start, b"REMOTE_PAGER_READY")?;
        // Leaving the alternate screen can restore the previous pager's READY
        // text. Require a newly emitted marker before reading this run's files.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.output[start..]
            .windows(b"REMOTE_PAGER_READY".len())
            .any(|bytes| bytes == b"REMOTE_PAGER_READY")
        {
            ensure!(
                Instant::now() < deadline,
                "Current remote pager never became ready"
            );
            session.pump()?;
            thread::sleep(Duration::from_millis(10));
        }
        let cache_path = PathBuf::from(fs::read_to_string(local.join("cache-path"))?);
        let cache = cache_path.parent().unwrap().parent().unwrap().to_path_buf();
        let private_root = temporary.join(format!("vimdir-{}", unsafe { libc::getuid() }));
        ensure!(
            cache.parent() == Some(private_root.as_path()),
            "Preview escaped the private per-user directory"
        );
        eprintln!("Reading preview cache {}", cache.display());
        ensure!(
            cache_path.file_name() == Some(std::ffi::OsStr::new(name)),
            "Preview lost filename"
        );
        ensure!(
            fs::read(local.join("payload"))? == fs::read(&source)?,
            "Viewer received wrong content"
        );
        ensure!(
            fs::read(cache.join("download.gz"))?[..2] == [0x1f, 0x8b],
            "Transfer was not gzip"
        );
        ensure!(
            fs::metadata(&cache)?.permissions().mode() & 0o777 == 0o700,
            "Cache is not private"
        );
        let viewer_cwd = fs::read_to_string(local.join("viewer-cwd"))?;
        ensure!(
            viewer_cwd == format!("{}\n", local.display()),
            "Viewer cwd changed: {viewer_cwd:?}"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"F12Menu")?;
        ensure!(!cache.exists(), "Viewer left temporary files");
        session.wait_for(start, b"1 marked")?;
    }
    let downloads = fs::read(local.join("downloads"))?;
    for query in ["boundary", "growing"] {
        select(&mut session, query)?;
        if query == "growing" {
            File::options()
                .write(true)
                .open(&growing)?
                .set_len(10_000_000)?;
        }
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOR")?;
        session.wait_for(start, b"Remote preview refused")?;
        session.wait_for(start, b"10,000,000 bytes")?;
        ensure!(
            fs::read(local.join("downloads"))? == downloads,
            "Oversized preview started download"
        );
        let dismissed = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(dismissed, b"[NORMAL]")?;
    }
    select(&mut session, "source")?;
    for flag in ["missing-remote", "missing-local"] {
        fs::write(local.join(flag), b"enabled")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOR")?;
        session.wait_for(start, b"Remote operation failed")?;
        session.wait_for(start, b"gzip unavailable")?;
        let dismissed = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(dismissed, b"[NORMAL]")?;
        fs::remove_file(local.join(flag))?;
    }
    fs::write(local.join("slow"), b"enabled")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1bOR")?;
    session.wait_for(start, b"Downloading remote preview")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !local.join("started").exists() {
        ensure!(
            Instant::now() < deadline,
            "Download never started; cancellation check would be vacuous"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let dismissed = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(dismissed, b"[NORMAL]")?;
    session.wait_for(start, b"Remote operation cancelled")?;
    fs::remove_file(local.join("slow"))?;
    fs::remove_file(&pager)?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1bOR")?;
    session.wait_for(start, b"Operation failed")?;
    session.wait_for(start, b"Pager")?;
    let dismissed = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(dismissed, b"[NORMAL]")?;
    ensure!(
        fs::read(&source)? == b"remote preview ground truth\n",
        "Preview modified source"
    );
    ensure!(
        fs::read(remote.join("keep.txt"))? == b"negative control",
        "Unselected file changed"
    );
    ensure!(
        !local.join("PWNED").exists() && !remote.join("PWNED").exists(),
        "Filename was executed"
    );
    session.finish()?;
    for entry in fs::read_dir(temporary.join(format!("vimdir-{}", unsafe { libc::getuid() })))? {
        let path = entry?.path();
        ensure!(
            !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("vimdir-preview-"),
            "Preview failure or cancellation leaked {}",
            path.display()
        );
    }
    ensure!(
        fs::read_to_string(marker)? == format!("{}\n", local.display()),
        "Preview changed shell cwd"
    );
    Ok(())
}

#[test]
fn help_uses_the_pager_for_f1_and_menu_and_cleans_up_after_errors() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = test_temp_dir()?.join(format!(
        "vd-help-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing help pager fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let pager = fixture.join("pager tool");
        fs::write(
            &pager,
            r#"#!/bin/sh
set -eu
printf '%s\0' "$@" > "$HELP_RECORD/args"
for help_file do :; done
printf '%s' "$help_file" > "$HELP_RECORD/help-path"
cat -- "$help_file" > "$HELP_RECORD/help-content"
pwd -L > "$HELP_RECORD/pager-cwd"
printf 'HELP_PAGER_READY\n'
IFS= read -r response
exit "${HELP_EXIT_STATUS:-0}"
"#,
        )?;
        fs::set_permissions(&pager, fs::Permissions::from_mode(0o700))?;
        let path = std::env::var_os("PATH").context("PATH missing")?;
        for case in ["F1", "menu", "failed", "missing", "invalid"] {
            let root = fixture.join(case);
            let temporary = root.join("temporary");
            fs::create_dir_all(&temporary)?;
            fs::write(root.join("source-one.txt"), b"first source")?;
            fs::write(root.join("source-two.txt"), b"second source")?;
            fs::write(root.join("keep.txt"), b"unselected negative control")?;
            let config = root.join("home/.config/vimdir/config.yaml");
            fs::create_dir_all(config.parent().unwrap())?;
            // A .txt association must not capture the help's temporary .txt file.
            fs::write(
                &config,
                "viewers: {txt: {command: [must-not-run-help-viewer, '$path']}}",
            )?;
            let pager_command = match case {
                "missing" => root.join("missing-pager").display().to_string(),
                "invalid" => "'unterminated".into(),
                _ => format!("'{}' --flag 'two words'", pager.display()),
            };
            let marker = fixture.join(format!("{case}-cwd"));
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &marker,
                &path,
                &[
                    ("PAGER", std::ffi::OsStr::new(&pager_command)),
                    ("HELP_RECORD", root.as_os_str()),
                    ("TMPDIR", temporary.as_os_str()),
                    (
                        "HELP_EXIT_STATUS",
                        std::ffi::OsStr::new(if case == "failed" { "2" } else { "0" }),
                    ),
                ],
            )?;
            session
                .terminal
                .write_all(b"/source-one\r /source-two\r /source-one\r")?;
            session.wait_for(0, b"2 marked")?;
            let start = session.output.len();
            session.terminal.write_all(if case == "menu" {
                b"\x1b[24~jjjjjjjj\r"
            } else {
                b"\x1bOP"
            })?;
            if matches!(case, "missing" | "invalid") {
                session.wait_for(start, b"Operation failed")?;
                session.wait_for(
                    start,
                    if case == "missing" {
                        b"Help pager"
                    } else {
                        b"Invalid PAGER"
                    },
                )?;
                ensure!(!root.join("args").exists(), "Invalid pager was launched");
            } else {
                session.wait_for(start, b"HELP_PAGER_READY")?;
                eprintln!("Reading help pager records in {}", root.display());
                let help = PathBuf::from(fs::read_to_string(root.join("help-path"))?);
                ensure!(
                    help.parent()
                        == Some(
                            temporary
                                .join(format!("vimdir-{}", unsafe { libc::getuid() }))
                                .as_path()
                        ),
                    "Help ignored the per-user TMPDIR directory"
                );
                ensure!(
                    fs::metadata(&help)?.permissions().mode() & 0o777 == 0o600,
                    "Help file is not private"
                );
                let args = fs::read(root.join("args"))?;
                let actual: Vec<_> = args
                    .split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .collect();
                ensure!(
                    actual
                        == [
                            b"--flag".as_slice(),
                            b"two words",
                            help.as_os_str().as_encoded_bytes()
                        ],
                    "PAGER arguments changed"
                );
                let content = fs::read_to_string(root.join("help-content"))?;
                ensure!(
                    content.starts_with("vimdir")
                        && content.contains("FTP and DOS execution are not implemented"),
                    "Pager received truncated help"
                );
                ensure!(
                    fs::read_to_string(root.join("pager-cwd"))? == format!("{}\n", root.display()),
                    "Help changed cwd"
                );
                let start = session.output.len();
                session.terminal.write_all(b"\r")?;
                session.wait_for(
                    start,
                    if case == "failed" {
                        b"Operation failed"
                    } else {
                        b"F12Menu"
                    },
                )?;
                wait_for_help_cleanup(&temporary)?;
                ensure!(!help.exists(), "Pager exit left a help file");
                if case == "failed" {
                    session.wait_for(start, b"exited with")?;
                }
            }
            if matches!(case, "failed" | "missing" | "invalid") {
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
            }
            wait_for_help_cleanup(&temporary)?;
            session.wait_for(start, b"2 marked")?;
            let start = session.output.len();
            session.terminal.write_all(b"r")?;
            session.wait_for(start, b"[INPUT]")?;
            session.wait_for(start, b"source-one.txt")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.finish()?;
            ensure!(
                fs::read(root.join("source-one.txt"))? == b"first source"
                    && fs::read(root.join("source-two.txt"))? == b"second source",
                "Help modified selected files"
            );
            ensure!(
                fs::read(root.join("keep.txt"))? == b"unselected negative control",
                "Help changed an unrelated file"
            );
            ensure!(
                fs::read_to_string(marker)? == format!("{}\n", root.display()),
                "Help changed shell cwd"
            );
        }
        Ok(())
    })();
    eprintln!("Removing help pager fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn help_defaults_to_real_less_and_searches_beyond_the_first_screen() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = test_temp_dir()?.join(format!(
        "vd-help-less-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing real less help fixture {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let bin = fixture.join("bin");
        let temporary = fixture.join("temporary");
        fs::create_dir(&bin)?;
        fs::create_dir(&temporary)?;
        let less = bin.join("less");
        fs::write(
            &less,
            "#!/bin/sh\nprintf '%s' \"$1\" > \"$HELP_RECORD/help-path\"\nexec /usr/bin/less \"$@\"\n",
        )?;
        fs::set_permissions(less, fs::Permissions::from_mode(0o700))?;
        fs::write(fixture.join("keep.txt"), b"negative control")?;
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").context("PATH missing")?,
        )))?;
        let marker = fixture.join("cwd");
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &fixture,
            &marker,
            &path,
            &[
                ("HELP_RECORD", fixture.as_os_str()),
                ("TMPDIR", temporary.as_os_str()),
                ("LESS", std::ffi::OsStr::new("")),
                ("LESSOPEN", std::ffi::OsStr::new("")),
                ("LESSCLOSE", std::ffi::OsStr::new("")),
                ("LESSHISTFILE", std::ffi::OsStr::new("-")),
                ("LC_ALL", std::ffi::OsStr::new("C")),
            ],
        )?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOP")?;
        session.wait_for(start, b"NORMAL / VISUAL")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("FTP and DOS execution are not implemented"),
            "Search negative control already visible"
        );
        let help = PathBuf::from(fs::read_to_string(fixture.join("help-path"))?);
        let start = session.output.len();
        session.terminal.write_all(b"/FTP and DOS execution\r")?;
        session.wait_for(start, b"FTP and DOS execution are not implemented")?;
        let start = session.output.len();
        session.terminal.write_all(b"q")?;
        session.wait_for(start, b"F12Menu")?;
        wait_for_help_cleanup(&temporary)?;
        ensure!(!help.exists(), "Default pager leaked help");
        session.finish()?;
        ensure!(
            fs::read(fixture.join("keep.txt"))? == b"negative control",
            "Help modified a local file"
        );
        ensure!(
            fs::read_to_string(marker)? == format!("{}\n", fixture.display()),
            "Help changed shell cwd"
        );
        Ok(())
    })();
    eprintln!("Removing real less help fixture {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

fn wait_for_help_cleanup(temporary: &Path) -> Result<()> {
    let temporary = temporary.join(format!("vimdir-{}", unsafe { libc::getuid() }));
    ensure!(
        temporary.is_dir(),
        "Private temporary directory was never created: {}",
        temporary.display()
    );
    // The shell wrapper keeps its cwd handoff in the same private directory.
    // Terminal restoration can precede cleanup; await actual filesystem state.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut remaining = Vec::new();
        for entry in fs::read_dir(&temporary)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("vimdir-help-")
            {
                remaining.push(entry.path());
            }
        }
        if remaining.is_empty() {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Help files leaked: {remaining:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_connection_text(session: &mut Session, expected: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        let contents = session.screen.screen().contents();
        let lines: Vec<_> = contents.lines().collect();
        let field = lines
            .iter()
            .position(|line| line.contains("SFTP: SSH alias"))
            .and_then(|index| lines.get(index + 1))
            .and_then(|line| line.split('║').nth(1))
            .map(str::trim);
        if field == Some(expected) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Connection field did not become {expected:?}: {contents}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_edit_cursor(session: &mut Session, expected_before_cursor: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        let screen = session.screen.screen();
        let (row, column) = screen.cursor_position();
        let before: String = (0..column)
            .filter_map(|column| screen.cell(row, column))
            .filter(|cell| !cell.is_wide_continuation())
            .map(|cell| cell.contents())
            .collect();
        if !screen.hide_cursor() && before.ends_with(expected_before_cursor) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Editable cursor missing after {expected_before_cursor:?}; hidden={}, position=({row}, {column}), preceding={before:?}: {}",
            screen.hide_cursor(),
            screen.contents()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_hidden_edit_cursor(session: &mut Session) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        if session.screen.screen().hide_cursor() {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Read-only dialog retained an editing cursor: {}",
            session.screen.screen().contents()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn copy_move_destination_bookmarks_cycle_focus_and_use_the_selected_folder() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-destination-bookmarks-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing destination bookmark fixtures {}", root.display());
    let source = root.join("source");
    let first = root.join("first destination");
    let last = root.join("last destination");
    let typed = root.join("typed destination");
    let state = root.join("state");
    for directory in [
        source.join("home"),
        first.clone(),
        last.clone(),
        typed.clone(),
        state.join("vimdir"),
    ] {
        fs::create_dir_all(directory)?;
    }
    for name in ["copy.txt", "move.txt", "typed.txt"] {
        fs::write(source.join(name), name.as_bytes())?;
    }
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let environment = [("XDG_STATE_HOME", state.as_os_str())];
        let mut session =
            Session::launch_with_env("/bin/bash", &source, &root.join("cwd"), &path, &environment)?;
        let start = session.output.len();
        session.terminal.write_all(b"/copy\rc")?;
        session.wait_for(start, b"Copy to directory")?;
        session.terminal.write_all(b"\t\x1b[Z")?;
        wait_for_edit_cursor(&mut session, &format!("{}/", source.display()))?;
        ensure!(
            !session.screen.screen().contents().contains("Bookmarks"),
            "Empty bookmarks added a list"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;

        let storage = state.join("vimdir/bookmarks.yaml");
        eprintln!("Writing destination bookmarks {}", storage.display());
        fs::write(
            &storage,
            format!(
                "local:\n  a: {:?}\n  z: {:?}\nssh:\n  other-host:\n    other-user:\n      b: {:?}\n",
                first.to_str().unwrap(),
                last.to_str().unwrap(),
                typed.to_str().unwrap()
            ),
        )?;
        let mut session =
            Session::launch_with_env("/bin/bash", &source, &root.join("cwd"), &path, &environment)?;
        let start = session.output.len();
        session.terminal.write_all(b"/copy\rc")?;
        session.wait_for(start, b"Bookmarks")?;
        wait_for_edit_cursor(&mut session, &format!("{}/", source.display()))?;
        ensure!(
            !session.screen.screen().contents().contains("other-host"),
            "SSH bookmark scope leaked into local dialog"
        );
        session.terminal.write_all(b"\t")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        // Typing while a bookmark is focused must not corrupt the saved text.
        session.terminal.write_all(b"ignored\t\t")?;
        wait_for_edit_cursor(&mut session, &format!("{}/", source.display()))?;
        ensure!(
            first.read_dir()?.next().is_none() && last.read_dir()?.next().is_none(),
            "Focus cycling performed a copy"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\t\r")?;
        session.wait_for(start, b"Done")?;
        eprintln!(
            "Reading copied destination {}",
            first.join("copy.txt").display()
        );
        ensure!(
            fs::read(first.join("copy.txt"))? == b"copy.txt" && source.join("copy.txt").exists(),
            "Copy used wrong destination or removed source"
        );

        let start = session.output.len();
        session.terminal.write_all(b"/move\rM")?;
        session.wait_for(start, b"Move to directory")?;
        session.terminal.write_all(b"\x1b[Z")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        // Reverse Tab selects the last bookmark; arrows follow visual order.
        session.terminal.write_all(b"\x1b[A\x1b[B")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        eprintln!(
            "Reading moved destination {}",
            last.join("move.txt").display()
        );
        ensure!(
            fs::read(last.join("move.txt"))? == b"move.txt"
                && !source.join("move.txt").exists()
                && !first.join("move.txt").exists(),
            "Move used wrong bookmark"
        );

        let start = session.output.len();
        session.terminal.write_all(b"/typed\rc")?;
        session.wait_for(start, b"Copy to directory")?;
        session
            .terminal
            .write_all(format!("\x15{}/", typed.display()).as_bytes())?;
        session.terminal.write_all(b"\t\t\t")?;
        wait_for_edit_cursor(&mut session, &format!("{}/", typed.display()))?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        eprintln!(
            "Reading typed destination {}",
            typed.join("typed.txt").display()
        );
        ensure!(
            fs::read(typed.join("typed.txt"))? == b"typed.txt" && source.join("typed.txt").exists(),
            "Cycling lost typed destination"
        );
        ensure!(
            !last.join("copy.txt").exists() && !first.join("typed.txt").exists(),
            "Unselected destinations were modified"
        );
        session.finish()?;
        Ok(())
    })();
    eprintln!("Removing destination bookmark fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
fn editable_dialogs_show_cursors_and_read_only_dialogs_hide_them() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-edit-cursors-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing text cursor fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("source.txt"), b"source negative control")?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &root.join("cwd"),
            &path,
            &[("NO_COLOR", std::ffi::OsStr::new(""))],
        )?;
        session.terminal.write_all(b"/source\r")?;
        let text = "caret中e\u{301}-tail";
        for (keys, title) in [
            (b"\x1b[18~".as_slice(), "Create directory"),
            (b"r".as_slice(), "Rename to"),
            (b"c".as_slice(), "Copy to directory"),
            (b"M".as_slice(), "Move to directory"),
            (b":".as_slice(), ": vimdir command"),
            (b"!".as_slice(), "! Shell command"),
            (b"+".as_slice(), "Select wildcard"),
            (b"-".as_slice(), "Deselect wildcard"),
        ] {
            let start = session.output.len();
            session.terminal.write_all(keys)?;
            session.wait_for(start, title.as_bytes())?;
            session.terminal.write_all(b"\x15")?;
            session.terminal.write_all(text.as_bytes())?;
            wait_for_edit_cursor(&mut session, text)?;
            if title == "Create directory" {
                session.terminal.write_all(b"\x15")?;
                wait_for_edit_cursor(&mut session, "║")?;
                session
                    .terminal
                    .write_all(format!("{}中-END", "界".repeat(80)).as_bytes())?;
                wait_for_edit_cursor(&mut session, "中-END")?;
            }
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            wait_for_hidden_edit_cursor(&mut session)?;
        }
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[24~")?;
        session.wait_for(start, b"[MENU]")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        let labels = menu_labels(&mut session)?;
        let start = session.output.len();
        choose_menu_label(&mut session, &labels, "Change directory")?;
        session.wait_for(start, b"Change directory")?;
        session.terminal.write_all(b"\x15")?;
        session.terminal.write_all(text.as_bytes())?;
        wait_for_edit_cursor(&mut session, text)?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"s")?;
        session.wait_for(start, b"SFTP: SSH alias")?;
        session.terminal.write_all(text.as_bytes())?;
        wait_for_edit_cursor(&mut session, text)?;
        session.terminal.write_all(b"\x1b[H")?;
        wait_for_edit_cursor(&mut session, "║")?;
        session.terminal.write_all(b"\x1b[C")?;
        wait_for_edit_cursor(&mut session, "║c")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"C")?;
        session.wait_for(start, b"Compress files/folders")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        session.terminal.write_all(b"\x1b[B\x15")?;
        session.terminal.write_all(text.as_bytes())?;
        wait_for_edit_cursor(&mut session, text)?;
        session.terminal.write_all(b"\x1b[B")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        session.terminal.write_all(b"\x1b[A")?;
        wait_for_edit_cursor(&mut session, text)?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"d")?;
        session.wait_for(start, b"trash:")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading text cursor negative control {}",
            root.join("source.txt").display()
        );
        ensure!(
            fs::read(root.join("source.txt"))? == b"source negative control",
            "Cursor checks modified the source"
        );
        ensure!(
            !root.join(text).exists(),
            "Cancelled editing created a directory"
        );
        Ok(())
    })();
    eprintln!("Removing text cursor fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn search_fields_show_editing_cursors_in_main_destination_and_tree_views() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-search-cursors-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing search cursor fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("source.txt"), b"negative control")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
        let text = "caret中tail";
        session.terminal.write_all(format!("/{text}").as_bytes())?;
        wait_for_edit_cursor(&mut session, &format!("/{text}"))?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        let start = session.output.len();
        session.terminal.write_all(b"/source\rc\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        wait_for_listing_ready(&mut session)?;
        wait_for_hidden_edit_cursor(&mut session)?;
        session.terminal.write_all(format!("/{text}").as_bytes())?;
        wait_for_edit_cursor(&mut session, &format!("/{text}"))?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[DESTINATION]")?;
        wait_for_hidden_edit_cursor(&mut session)?;
        let start = session.output.len();
        session.terminal.write_all(b"q")?;
        session.wait_for(start, b"[INPUT]")?;
        wait_for_edit_cursor(&mut session, "/")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        for open in [b"\x1b[21~".as_slice(), b"c\x1b[21~".as_slice()] {
            let start = session.output.len();
            session.terminal.write_all(open)?;
            session.wait_for(start, b"MCD")?;
            wait_for_hidden_edit_cursor(&mut session)?;
            session.terminal.write_all(format!("/{text}").as_bytes())?;
            wait_for_edit_cursor(&mut session, &format!("SEARCH /{text}"))?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[TREE]")?;
            wait_for_hidden_edit_cursor(&mut session)?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            if open.starts_with(b"c") {
                session.wait_for(start, b"[INPUT]")?;
                wait_for_edit_cursor(&mut session, "/")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
            } else {
                session.wait_for(start, b"[NORMAL]")?;
            }
        }
        session.finish()?;
        eprintln!(
            "Reading search cursor negative control {}",
            root.join("source.txt").display()
        );
        ensure!(
            fs::read(root.join("source.txt"))? == b"negative control",
            "Search cursor checks changed files"
        );
        Ok(())
    })();
    eprintln!("Removing search cursor fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn f9_information_adds_optional_file_output_and_preserves_metadata_and_sources() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture = test_temp_dir()?.join(format!(
        "vd-file-info-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing F9 identification fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let original_path = std::env::var_os("PATH").context("PATH missing")?;
        for case in ["available", "absent", "failed", "system"] {
            let root = fixture.join(case);
            let bin = root.join("bin");
            fs::create_dir_all(root.join("home"))?;
            fs::create_dir(&bin)?;
            for program in ["mktemp", "rm", "touch"] {
                symlink(Path::new("/usr/bin").join(program), bin.join(program))?;
            }
            let source = root.join("probe $(touch PWNED) 'quoted'.txt");
            let payload = b"known information payload\n";
            fs::write(&source, payload)?;
            fs::write(root.join("keep.txt"), b"negative control")?;
            if matches!(case, "available" | "failed") {
                let program = bin.join("file");
                let response = if case == "available" {
                    "printf 'fixture file description\\n'\n"
                } else {
                    "printf 'fixture file failure\\n' >&2\nexit 23\n"
                };
                fs::write(
                    &program,
                    format!("#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$INFO_RECORD/args\"\n{response}"),
                )?;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
            }
            let system_output = if case == "system" {
                match Command::new("file")
                    .args(["--brief", "--"])
                    .arg(&source)
                    .env("LC_ALL", "C")
                    .output()
                {
                    Ok(output) => Some(output),
                    Err(error) if error.kind() == ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                }
            } else {
                None
            };
            let search_path = if case == "system" {
                original_path.clone()
            } else {
                bin.into_os_string()
            };
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &root.join("cwd"),
                &search_path,
                &[
                    ("INFO_RECORD", root.as_os_str()),
                    ("LC_ALL", std::ffi::OsStr::new("C")),
                ],
            )?;
            let start = session.output.len();
            session.terminal.write_all(b"/probe\r /probe\r\x1b[20~")?;
            session.wait_for(start, b"File information")?;
            session.wait_for(start, format!("Size: {} bytes", payload.len()).as_bytes())?;
            session.wait_for(start, b"Mode:")?;
            session.wait_for(start, b"File type (file):")?;
            match case {
                "available" => session.wait_for(start, b"fixture file description")?,
                "failed" => {
                    session.wait_for(start, b"[VIMDIR-14]")?;
                    session.wait_for(start, b"fixture file failure")?;
                }
                "system" => match system_output {
                    Some(output) if output.status.success() => {
                        let description = String::from_utf8_lossy(&output.stdout);
                        ensure!(
                            !description.trim().is_empty(),
                            "Independent file result was empty"
                        );
                        session.wait_for(start, description.trim().as_bytes())?;
                    }
                    Some(_) => session.wait_for(start, b"[VIMDIR-14]")?,
                    None => session.wait_for(start, b"Unavailable:")?,
                },
                "absent" => session.wait_for(start, b"Unavailable:")?,
                _ => unreachable!(),
            }
            if matches!(case, "available" | "failed") {
                eprintln!(
                    "Reading file identification arguments {}",
                    root.join("args").display()
                );
                let mut expected = b"--brief\0--\0".to_vec();
                expected.extend_from_slice(source.as_os_str().as_encoded_bytes());
                expected.push(0);
                ensure!(
                    fs::read(root.join("args"))? == expected,
                    "file did not receive literal path arguments"
                );
            }
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.wait_for(start, b"1 marked")?;
            session.finish()?;
            eprintln!(
                "Reading F9 identification negative controls {} and {}",
                source.display(),
                root.join("keep.txt").display()
            );
            ensure!(fs::read(&source)? == payload, "F9 changed the source");
            ensure!(
                fs::read(root.join("keep.txt"))? == b"negative control",
                "F9 changed an unrelated file"
            );
            ensure!(
                !root.join("PWNED").exists(),
                "F9 executed a filename as shell code"
            );
        }
        Ok(())
    })();
    eprintln!("Removing F9 identification fixtures {}", fixture.display());
    fs::remove_dir_all(fixture)?;
    result
}

#[test]
fn logging_defaults_are_lazy_and_feature_switches_leave_shell_handoffs_working() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vd-logging-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing logging PTY fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        for (case, yaml, diagnostic_group) in [
            ("missing", None, None),
            ("defaults", Some("logging: {}"), None),
            ("disabled", Some("logging: {errors: false}"), None),
            (
                "ssh-only",
                Some("logging: {errors: false, ssh: true}"),
                None,
            ),
            (
                "ssh-prompt",
                Some("logging: {errors: false, ssh: true}"),
                Some("ssh"),
            ),
            (
                "navigation",
                Some("logging: {errors: false, navigation: true}"),
                Some("navigation"),
            ),
            (
                "app",
                Some("logging: {errors: false, app: true}"),
                Some("app"),
            ),
        ] {
            let root = fixture.join(case);
            let base = root.join("temporary");
            let child = root.join("child");
            let config = root.join("home/.config/vimdir/config.yaml");
            let marker = root.join("final-cwd");
            eprintln!("Writing logging case fixtures {}", root.display());
            fs::create_dir_all(config.parent().unwrap())?;
            fs::create_dir(&base)?;
            fs::create_dir(&child)?;
            fs::write(base.join("keep"), b"negative control")?;
            if let Some(yaml) = yaml {
                eprintln!("Writing logging config {}", config.display());
                fs::write(&config, yaml)?;
            }
            let private = base.join(format!("vimdir-{}", unsafe { libc::getuid() }));
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &marker,
                &path,
                &[("TMPDIR", base.as_os_str())],
            )?;
            wait_for_fresh_listing_ready(&mut session, 0)?;
            if case == "ssh-prompt" {
                let start = session.output.len();
                session.terminal.write_all(b"s")?;
                session.wait_for(start, b"SFTP: SSH alias")?;
                let start = session.output.len();
                session.terminal.write_all(b"\x1b")?;
                session.wait_for(start, b"[NORMAL]")?;
            }
            session.shell_command("cd child")?;
            ensure!(
                session
                    .screen
                    .screen()
                    .contents()
                    .contains(&child.to_string_lossy().to_string()),
                "Shell handoff did not change cwd for {case}"
            );
            let list_logs = || -> Result<Vec<PathBuf>> {
                eprintln!("Reading log directory {}", private.display());
                Ok(fs::read_dir(&private)?
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|path| path.extension().is_some_and(|extension| extension == "log"))
                    .collect())
            };
            ensure!(
                list_logs()?.is_empty() == diagnostic_group.is_none(),
                "Unexpected diagnostic logging for {case}"
            );
            // A failed shell command exercises the real application error boundary.
            session.shell_command("false")?;
            ensure!(
                session
                    .frames
                    .iter()
                    .any(|(_, frame)| frame.contains("Command exited with")),
                "Failure was not shown in the UI for {case}"
            );
            if !matches!(case, "missing" | "defaults") {
                ensure!(
                    session
                        .frames
                        .iter()
                        .any(|(_, frame)| frame.contains("Error logging disabled")),
                    "Error dialog incorrectly promised a log for {case}"
                );
            }
            session.finish()?;
            eprintln!("Reading shell cwd marker {}", marker.display());
            ensure!(
                fs::read_to_string(&marker)?.trim_end() == child.to_str().unwrap(),
                "Shell cwd handoff failed for {case}"
            );
            let logs = list_logs()?;
            let errors_enabled = matches!(case, "missing" | "defaults");
            ensure!(
                logs.len() == usize::from(errors_enabled || diagnostic_group.is_some()),
                "Unexpected session log count for {case}: {logs:?}"
            );
            if let Some(log) = logs.first() {
                eprintln!("Reading session log {}", log.display());
                let text = fs::read_to_string(log)?;
                ensure!(
                    text.contains("ERROR app") == errors_enabled,
                    "Error switch ignored for {case}: {text}"
                );
                ensure!(
                    text.contains("TRACE ssh") == (case == "ssh-prompt")
                        && !text.contains("TRACE files"),
                    "Disabled feature emitted diagnostics: {text}"
                );
                if let Some(group) = diagnostic_group {
                    ensure!(
                        text.contains(&format!("TRACE {group}")),
                        "Enabled group produced no events: {text}"
                    );
                } else {
                    ensure!(
                        !text.contains("TRACE "),
                        "Default session produced diagnostic events: {text}"
                    );
                }
            }
            eprintln!("Reading temporary resource directory {}", private.display());
            let remaining = fs::read_dir(&private)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<std::io::Result<Vec<_>>>()?;
            ensure!(
                remaining == logs,
                "Transient resources leaked: {remaining:?}"
            );
            eprintln!("Reading negative control {}", base.join("keep").display());
            ensure!(
                fs::read(base.join("keep"))? == b"negative control",
                "Cleanup changed an unrelated file"
            );
        }
        Ok(())
    })();
    eprintln!("Removing logging PTY fixtures {}", fixture.display());
    fs::remove_dir_all(fixture)?;
    result
}

#[test]
fn runtime_logs_help_and_shell_handoff_share_the_private_uid_directory() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = test_temp_dir()?.join(format!(
        "vd-temp-layout-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let base = fixture.join("temporary");
    let root = fixture.join("work");
    let private = base.join(format!("vimdir-{}", unsafe { libc::getuid() }));
    eprintln!("Writing temporary-layout fixtures {}", fixture.display());
    fs::create_dir_all(root.join("home/.config/vimdir"))?;
    eprintln!(
        "Writing logging configuration {}",
        root.join("home/.config/vimdir/config.yaml").display()
    );
    fs::write(
        root.join("home/.config/vimdir/config.yaml"),
        "logging: {app: true}\n",
    )?;
    fs::create_dir(&base)?;
    fs::write(base.join("keep"), b"negative control")?;
    let pager = fixture.join("pager");
    fs::write(
        &pager,
        "#!/bin/sh\nprintf '%s' \"$1\" > \"$TEMP_RECORD/help-path\"\nprintf 'TEMP_PAGER_READY\\n'\nIFS= read -r ignored\n",
    )?;
    fs::set_permissions(&pager, fs::Permissions::from_mode(0o700))?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &fixture.join("cwd"),
            &path,
            &[
                ("TMPDIR", base.as_os_str()),
                ("PAGER", pager.as_os_str()),
                ("TEMP_RECORD", fixture.as_os_str()),
            ],
        )?;
        ensure!(
            fs::symlink_metadata(&private)?.is_dir(),
            "Private UID directory missing"
        );
        ensure!(
            fs::metadata(&private)?.permissions().mode() & 0o777 == 0o700,
            "Private temp root is accessible to other users"
        );
        let names: Vec<_> = fs::read_dir(&private)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        ensure!(
            names
                .iter()
                .any(|name| name.to_string_lossy().ends_with(".log")),
            "Session log was never created"
        );
        ensure!(
            names
                .iter()
                .any(|name| name.to_string_lossy().starts_with("vimdir-cwd.")),
            "Shell handoff was never created"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOP")?;
        session.wait_for(start, b"TEMP_PAGER_READY")?;
        eprintln!(
            "Reading help path fixture {}",
            fixture.join("help-path").display()
        );
        let help = PathBuf::from(fs::read_to_string(fixture.join("help-path"))?);
        ensure!(
            help.parent() == Some(private.as_path()),
            "Help was created outside the UID directory: {}",
            help.display()
        );
        ensure!(
            fs::read_to_string(&help)?.contains("vimdir · Modal Rust edition"),
            "Help cleanup check would be vacuous"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"[NORMAL]")?;
        wait_for_help_cleanup(&base)?;
        ensure!(!help.exists(), "Help file was not removed");
        session.finish()?;
        let remaining: Vec<_> = fs::read_dir(&private)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<_>>()?;
        ensure!(
            remaining.len() == 1 && remaining[0].extension() == Some(std::ffi::OsStr::new("log")),
            "Transient files remain after exit: {remaining:?}"
        );
        let mut top: Vec<_> = fs::read_dir(&base)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<std::io::Result<_>>()?;
        top.sort();
        let mut expected = vec![
            std::ffi::OsString::from("keep"),
            private.file_name().unwrap().to_owned(),
        ];
        expected.sort();
        ensure!(
            top == expected,
            "Vimdir littered the temporary base: {top:?}"
        );
        eprintln!(
            "Reading temporary-layout negative control {}",
            base.join("keep").display()
        );
        ensure!(
            fs::read(base.join("keep"))? == b"negative control",
            "Temporary cleanup touched an unrelated file"
        );
        Ok(())
    })();
    eprintln!("Removing temporary-layout fixtures {}", fixture.display());
    fs::remove_dir_all(fixture)?;
    result
}

fn wait_for_fresh_listing_ready(session: &mut Session, start: usize) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        let text = session.screen.screen().contents();
        if session.output.len() > start
            && !text.contains("reading directory")
            && !text.contains("reading dir ")
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Fresh directory listing did not finish: {text}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_listing_ready(session: &mut Session) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        let screen = session.screen.screen().contents();
        if !screen.contains("reading directory") && !screen.contains("reading dir ") {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Directory listing did not finish: {screen}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn save_directory_bookmark(session: &mut Session, letter: u8) -> Result<()> {
    wait_for_listing_ready(session)?;
    let start = session.output.len();
    session.terminal.write_all(b"m")?;
    session.wait_for(start, b"Set bookmark")?;
    let start = session.output.len();
    session.terminal.write_all(&[letter])?;
    session.wait_for(
        start,
        format!("Bookmark {} saved", letter as char).as_bytes(),
    )
}

fn jump_to_directory_bookmark(session: &mut Session, letter: u8, marker: &[u8]) -> Result<()> {
    wait_for_listing_ready(session)?;
    let start = session.output.len();
    session.terminal.write_all(b"'")?;
    session.wait_for(start, b"Jump to bookmark")?;
    let start = session.output.len();
    session.terminal.write_all(&[letter])?;
    session.wait_for(start, marker)
}

#[test]
fn directory_bookmarks_show_slots_persist_overwrite_and_work_in_destination_browser() -> Result<()>
{
    let root = test_temp_dir()?.join(format!(
        "vd-bookmark-ui-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let source = root.join("source");
    let destination = root.join("destination space");
    let alias = root.join("logical-destination");
    let state = root.join("state");
    eprintln!("Writing bookmark UI fixtures {}", root.display());
    fs::create_dir_all(source.join("home"))?;
    fs::create_dir(&destination)?;
    std::os::unix::fs::symlink(&destination, &alias)?;
    fs::write(source.join("payload.txt"), b"copy payload")?;
    fs::write(source.join("move-only.txt"), b"move payload")?;
    fs::write(source.join("source-keep.txt"), b"source negative control")?;
    fs::write(
        destination.join("dest-marker.txt"),
        b"destination negative control",
    )?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let environment = [("XDG_STATE_HOME", state.as_os_str())];
        let mut session =
            Session::launch_with_env("/bin/bash", &source, &root.join("cwd"), &path, &environment)?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"No saved bookmarks")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"/payload\r m")?;
        session.wait_for(start, b"Set bookmark")?;
        session.wait_for(start, b"[empty]")?;
        session.wait_for(start, b"Choose a-z")?;
        let start = session.output.len();
        session.terminal.write_all(b"b")?;
        session.wait_for(start, b"Bookmark b saved")?;
        ensure!(
            session.screen.screen().contents().contains("1 marked"),
            "Saving a bookmark cleared file marks"
        );
        save_directory_bookmark(&mut session, b'c')?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!(":cd '{}'\r", destination.display()).as_bytes())?;
        session.wait_for(start, b"dest-marker.txt")?;
        save_directory_bookmark(&mut session, b'a')?;
        let start = session.output.len();
        session.terminal.write_all(b"m")?;
        session.wait_for(start, b"Set bookmark")?;
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .contains(&format!("a  {}", destination.display())),
            "Set dialog did not show occupied a slot"
        );
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .contains(&format!("c  {}", source.display())),
            "Set dialog did not show the slot about to be overwritten"
        );
        let start = session.output.len();
        session.terminal.write_all(b"c")?;
        session.wait_for(start, b"Bookmark c saved")?;
        jump_to_directory_bookmark(&mut session, b'b', b"payload.txt")?;
        jump_to_directory_bookmark(&mut session, b'c', b"dest-marker.txt")?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!(":cd '{}'\r", alias.display()).as_bytes())?;
        session.wait_for(start, b"dest-marker.txt")?;
        save_directory_bookmark(&mut session, b'z')?;
        session.finish()?;
        let history = state.join("vimdir/bookmarks.yaml");
        eprintln!("Reading persisted bookmark UI state {}", history.display());
        let saved = fs::read(&history)?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &source,
            &root.join("cwd-again"),
            &path,
            &environment,
        )?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"Jump to bookmark")?;
        session.wait_for(start, b"logical-destination")?;
        let start = session.output.len();
        session.terminal.write_all(b"q")?;
        session.wait_for(start, b"Bookmark q is not set")?;
        ensure!(
            fs::read(&history)? == saved,
            "Missing bookmark lookup modified storage"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"m")?;
        session.wait_for(start, b"Set bookmark")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[F")?;
        session.wait_for(start, b"logical-destination")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        ensure!(
            fs::read(&history)? == saved,
            "Cancelling the slot list overwrote a bookmark"
        );
        let start = session.output.len();
        session.terminal.write_all(b"/payload\rc\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"Jump to bookmark")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[DESTINATION]")?;
        jump_to_directory_bookmark(&mut session, b'a', b"dest-marker.txt")?;
        save_directory_bookmark(&mut session, b'y')?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[INPUT]")?;
        ensure!(
            !destination.join("payload.txt").exists(),
            "Bookmark chooser executed the copy before destination confirmation"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        eprintln!(
            "Reading bookmark copy result {}",
            destination.join("payload.txt").display()
        );
        ensure!(
            fs::read(destination.join("payload.txt"))? == b"copy payload",
            "Bookmark copy used the wrong directory"
        );
        ensure!(
            fs::read(source.join("payload.txt"))? == b"copy payload",
            "Bookmark copy removed its source"
        );
        let start = session.output.len();
        session.terminal.write_all(b"/move-only\rM\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        jump_to_directory_bookmark(&mut session, b'y', b"payload.txt")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[20~")?;
        session.wait_for(start, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"Done")?;
        ensure!(
            !source.join("move-only.txt").exists(),
            "M did not move the source"
        );
        ensure!(
            fs::read(destination.join("move-only.txt"))? == b"move payload",
            "M moved to the wrong bookmark directory"
        );
        jump_to_directory_bookmark(&mut session, b'z', b"dest-marker.txt")?;
        session.finish()?;
        ensure!(
            fs::read_to_string(root.join("cwd-again"))? == format!("{}\n", destination.display()),
            "Persisted bookmark did not navigate after restart"
        );
        ensure!(
            fs::read(source.join("source-keep.txt"))? == b"source negative control",
            "Bookmarks changed an unrelated source"
        );
        ensure!(
            fs::read(destination.join("dest-marker.txt"))? == b"destination negative control",
            "Bookmarks changed an unrelated destination"
        );
        Ok(())
    })();
    eprintln!("Removing bookmark UI fixtures {}", root.display());
    fs::remove_dir_all(&root)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_f9_information_uses_server_file_and_preserves_metadata_if_unavailable() -> Result<()>
{
    use std::os::unix::fs::PermissionsExt;
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let remote = fixture.join("info-remote");
    eprintln!(
        "Writing remote F9 identification fixtures {}",
        remote.display()
    );
    fs::create_dir(&remote)?;
    let source = remote.join("probe $(printf injection) 'quoted'.txt");
    let payload = b"known remote identification payload\n";
    fs::write(&source, payload)?;
    fs::write(remote.join("keep.txt"), b"negative control")?;
    for case in ["available", "absent", "failed"] {
        let local = fixture.join(format!("info-local-{case}"));
        let bin = local.join("bin");
        let server_bin = remote.join(format!("bin-{case}"));
        fs::create_dir_all(local.join("home"))?;
        fs::create_dir(&bin)?;
        fs::create_dir(&server_bin)?;
        let record = remote.join(format!("args-{case}"));
        if case != "absent" {
            let program = server_bin.join("file");
            let response = if case == "available" {
                "printf 'remote file description\\n'\n"
            } else {
                "printf 'remote file failure\\n' >&2\nexit 23\n"
            };
            fs::write(
                &program,
                format!(
                    "#!/bin/sh\nprintf '%s\\0' \"$@\" > {}\n{response}",
                    shlex::try_quote(record.to_str().unwrap())?
                ),
            )?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        }
        let ssh = bin.join("ssh");
        let prefix = format!(
            "PATH={}; export PATH; ",
            shlex::try_quote(server_bin.to_str().unwrap())?
        );
        fs::write(
            &ssh,
            format!(
                "#!/bin/bash\nargs=(\"$@\")\nindex=$((${{#args[@]}} - 1))\ncase \"${{args[index]}}\" in\n  'command -v file '*) args[index]=\"$INFO_REMOTE_PREFIX${{args[index]}}\" ;;\nesac\nexec {} \"${{args[@]}}\"\n",
                shlex::try_quote(fixture.join("bin/ssh").to_str().unwrap())?
            ),
        )?;
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700))?;
        let client_file = bin.join("file");
        fs::write(
            &client_file,
            format!(
                "#!/bin/sh\nprintf used > {}\nprintf 'LOCAL FILE MUST NOT BE USED\\n'\n",
                shlex::try_quote(local.join("local-used").to_str().unwrap())?
            ),
        )?;
        fs::set_permissions(&client_file, fs::Permissions::from_mode(0o700))?;
        let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
            &std::env::var_os("PATH").context("PATH missing")?,
        )))?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &local,
            &local.join("cwd"),
            &path,
            &[("INFO_REMOTE_PREFIX", std::ffi::OsStr::new(&prefix))],
        )?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
        session.wait_for(start, b"keep.txt")?;
        wait_for_listing_ready(&mut session)?;
        let start = session.output.len();
        session.terminal.write_all(b"/probe\r\x1b[20~")?;
        session.wait_for(start, b"File information")?;
        session.wait_for(start, format!("Size: {} bytes", payload.len()).as_bytes())?;
        session.wait_for(start, b"Directory: false")?;
        session.wait_for(start, b"File type (file):")?;
        match case {
            "available" => session.wait_for(start, b"remote file description")?,
            "absent" => session.wait_for(start, b"Unavailable:")?,
            "failed" => {
                session.wait_for(start, b"[VIMDIR-14]")?;
                session.wait_for(start, b"remote file failure")?;
            }
            _ => unreachable!(),
        }
        ensure!(
            !local.join("local-used").exists(),
            "Remote info incorrectly invoked the local file command"
        );
        if case != "absent" {
            eprintln!(
                "Reading remote identification argument record {}",
                record.display()
            );
            let mut expected = b"--brief\0--\0".to_vec();
            expected.extend_from_slice(source.as_os_str().as_encoded_bytes());
            expected.push(0);
            ensure!(
                fs::read(&record)? == expected,
                "Remote file received a shell-expanded path"
            );
        }
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
    }
    eprintln!(
        "Reading remote identification negative controls {} and {}",
        source.display(),
        remote.join("keep.txt").display()
    );
    ensure!(
        fs::read(&source)? == payload,
        "Remote info changed the source"
    );
    ensure!(
        fs::read(remote.join("keep.txt"))? == b"negative control",
        "Remote info changed an unrelated file"
    );
    Ok(())
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_directory_bookmarks_are_scoped_and_work_in_move_destination_browser() -> Result<()> {
    use std::os::unix::fs::FileTypeExt;
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("bookmark-local");
    let remote = fixture.join("bookmark-remote");
    let destination = remote.join("saved folder");
    let state = local.join("state");
    let temporary = fixture.join("bt");
    let private = temporary.join(format!("vimdir-{}", unsafe { libc::getuid() }));
    eprintln!(
        "Writing SSH bookmark fixtures {} and {}",
        local.display(),
        remote.display()
    );
    fs::create_dir_all(local.join("home"))?;
    fs::create_dir_all(&destination)?;
    fs::create_dir(&temporary)?;
    fs::write(local.join("local-only.txt"), b"local negative control")?;
    fs::write(remote.join("remote-keep.txt"), b"remote negative control")?;
    fs::write(remote.join("move-source.txt"), b"remote move payload")?;
    fs::write(
        destination.join("dest-keep.txt"),
        b"destination negative control",
    )?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let environment = [
        ("XDG_STATE_HOME", state.as_os_str()),
        ("TMPDIR", temporary.as_os_str()),
    ];
    let mut session =
        Session::launch_with_env("/bin/bash", &local, &local.join("cwd"), &path, &environment)?;
    save_directory_bookmark(&mut session, b'a')?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"remote-keep.txt")?;
    let controls: Vec<_> = fs::read_dir(&private)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("ssh-")
        })
        .collect();
    ensure!(
        controls.len() == 1,
        "SSH control directory was not created in the private UID root: {controls:?}"
    );
    ensure!(
        fs::metadata(controls[0].join("s"))?.file_type().is_socket(),
        "SSH control-path check would be vacuous"
    );
    let start = session.output.len();
    session.terminal.write_all(b"'")?;
    session.wait_for(start, b"No saved bookmarks")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    save_directory_bookmark(&mut session, b'b')?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!(":cd '{}'\r", destination.display()).as_bytes())?;
    session.wait_for(start, b"dest-keep.txt")?;
    save_directory_bookmark(&mut session, b'a')?;
    jump_to_directory_bookmark(&mut session, b'b', b"move-source.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"/move-source\rM")?;
    session.wait_for(start, b"Move to directory")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[20~")?;
    session.wait_for(start, b"[DESTINATION]")?;
    wait_for_listing_ready(&mut session)?;
    jump_to_directory_bookmark(&mut session, b'a', b"dest-keep.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[20~")?;
    session.wait_for(start, b"[INPUT]")?;
    ensure!(
        remote.join("move-source.txt").exists() && !destination.join("move-source.txt").exists(),
        "Remote bookmark navigation executed the move early"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\r")?;
    session.wait_remote_complete(start)?;
    eprintln!(
        "Reading remote bookmark move result {}",
        destination.join("move-source.txt").display()
    );
    ensure!(
        fs::read(destination.join("move-source.txt"))? == b"remote move payload",
        "Remote F9 used a local or incorrect bookmark"
    );
    ensure!(
        !remote.join("move-source.txt").exists(),
        "Remote bookmark move kept its old path"
    );
    // Upload selects remote a (not local a), even though the remote pane is elsewhere.
    jump_to_directory_bookmark(&mut session, b'b', b"remote-keep.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"\t/local-only\rc")?;
    session.wait_for(start, b"Copy to remote directory")?;
    session.wait_for(start, b"Bookmarks")?;
    wait_for_edit_cursor(&mut session, &format!("{}/", remote.display()))?;
    ensure!(
        session
            .screen
            .screen()
            .contents()
            .contains(&format!("a  {}", destination.display())),
        "Upload did not show remote destination marks"
    );
    session.terminal.write_all(b"\t")?;
    wait_for_hidden_edit_cursor(&mut session)?;
    let start = session.output.len();
    session.terminal.write_all(b"\r")?;
    session.wait_for(start, b"Copy confirmation")?;
    ensure!(
        !destination.join("local-only.txt").exists(),
        "Bookmark selection skipped transfer confirmation"
    );
    session.terminal.write_all(b"y\r")?;
    session.wait_remote_complete(start)?;
    eprintln!(
        "Reading bookmark upload result {}",
        destination.join("local-only.txt").display()
    );
    ensure!(
        fs::read(destination.join("local-only.txt"))? == b"local negative control"
            && !remote.join("local-only.txt").exists(),
        "Upload used source or current-pane bookmarks"
    );
    // Download must show local a, while its source pane owns remote a and b.
    let start = session.output.len();
    session.terminal.write_all(b"\t/remote-keep\rc")?;
    session.wait_for(start, b"Copy to local directory")?;
    session.wait_for(start, b"Bookmarks")?;
    wait_for_edit_cursor(&mut session, &format!("{}/", local.display()))?;
    ensure!(
        session
            .screen
            .screen()
            .contents()
            .contains(&format!("a  {}", local.display())),
        "Download did not show local destination marks"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\t\r")?;
    session.wait_for(start, b"Copy confirmation")?;
    ensure!(
        !local.join("remote-keep.txt").exists(),
        "Download ran before confirmation"
    );
    session.terminal.write_all(b"y\r")?;
    session.wait_remote_complete(start)?;
    eprintln!(
        "Reading bookmark download result {}",
        local.join("remote-keep.txt").display()
    );
    ensure!(
        fs::read(local.join("remote-keep.txt"))? == b"remote negative control"
            && !destination.join("remote-keep.txt").exists(),
        "Download used SSH marks instead of local marks"
    );
    wait_for_listing_ready(&mut session)?;
    let start = session.output.len();
    session.terminal.write_all(b"\t'")?;
    session.wait_for(start, b"Jump to bookmark")?;
    ensure!(
        session
            .screen
            .screen()
            .contents()
            .contains(&format!("a  {}", local.display())),
        "Remote saving overwrote local a bookmark"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"s")?;
    session.wait_for(start, b"Close remote?")?;
    let start = session.output.len();
    session.terminal.write_all(b"y\r")?;
    session.wait_for(start, b"SFTP disconnected")?;
    // The target spelling changes, while OpenSSH resolves the same user/host.
    let user = Command::new("id").arg("-un").output()?;
    ensure!(
        user.status.success(),
        "Could not identify the disposable SSH user"
    );
    let username = std::str::from_utf8(&user.stdout)?.trim();
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{username}@{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"remote-keep.txt")?;
    jump_to_directory_bookmark(&mut session, b'a', b"dest-keep.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"m")?;
    session.wait_for(start, b"Set bookmark")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[3~")?;
    session.wait_for(start, b"Bookmark a deleted")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"'")?;
    session.wait_for(start, b"Jump to bookmark")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[3~")?;
    session.wait_for(start, b"Bookmark b deleted")?;
    session.wait_for(start, b"No saved bookmarks")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\t'")?;
    session.wait_for(start, b"Jump to bookmark")?;
    ensure!(
        session
            .screen
            .screen()
            .contents()
            .contains(&format!("a  {}", local.display())),
        "Deleting SSH bookmarks removed the local a slot"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    session.finish()?;
    eprintln!(
        "Reading SSH bookmark negative controls {} and {}",
        local.join("local-only.txt").display(),
        remote.join("remote-keep.txt").display()
    );
    ensure!(
        fs::read_dir(&private)?.all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("ssh-")),
        "SSH control directories leaked after exit"
    );
    ensure!(
        fs::read_dir(&temporary)?.count() == 1,
        "SSH wrote outside the private UID root"
    );
    ensure!(
        fs::read(local.join("local-only.txt"))? == b"local negative control",
        "Bookmarks modified unrelated local data"
    );
    ensure!(
        fs::read(remote.join("remote-keep.txt"))? == b"remote negative control",
        "Bookmarks modified unrelated remote data"
    );
    ensure!(
        fs::read(destination.join("dest-keep.txt"))? == b"destination negative control",
        "Bookmark move changed an unrelated destination"
    );
    Ok(())
}

#[test]
fn bookmark_delete_uses_highlighted_slot_in_both_lists_and_persists() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-bookmark-delete-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing bookmark deletion fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("keep.txt"), b"folder contents must survive")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
        for letter in b"abc" {
            save_directory_bookmark(&mut session, *letter)?;
        }
        let start = session.output.len();
        session.terminal.write_all(b"m")?;
        session.wait_for(start, b"Set bookmark")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[B\x1b[3~")?;
        session.wait_for(start, b"Bookmark b deleted")?;
        ensure!(
            session.screen.screen().contents().contains("b  [empty]"),
            "Delete in m did not clear the highlighted b slot"
        );
        ensure!(
            session
                .screen
                .screen()
                .contents()
                .contains(&format!("a  {}", root.display())),
            "Delete removed unhighlighted a slot"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"Jump to bookmark")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[B\x1b[3~")?;
        session.wait_for(start, b"Bookmark c deleted")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[A\x1b[3~")?;
        session.wait_for(start, b"Bookmark a deleted")?;
        session.wait_for(start, b"No saved bookmarks")?;
        let state = root.join("home/.local/state/vimdir/bookmarks.yaml");
        eprintln!("Reading deleted bookmark state {}", state.display());
        let empty = fs::read(&state)?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[3~")?;
        session.wait_for(start, b"No saved bookmark is selected")?;
        ensure!(
            fs::read(&state)? == empty,
            "Delete on an empty list modified state"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd-again"))?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"No saved bookmarks")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        save_directory_bookmark(&mut session, b'a')?;
        let start = session.output.len();
        session.terminal.write_all(b"/keep\rc\x1b[20~")?;
        session.wait_for(start, b"[DESTINATION]")?;
        wait_for_listing_ready(&mut session)?;
        let start = session.output.len();
        session.terminal.write_all(b"'")?;
        session.wait_for(start, b"Jump to bookmark")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[3~")?;
        session.wait_for(start, b"Bookmark a deleted")?;
        session.wait_for(start, b"No saved bookmarks")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[DESTINATION]")?;
        let start = session.output.len();
        session.terminal.write_all(b"q")?;
        session.wait_for(start, b"[INPUT]")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading bookmark deletion negative control {}",
            root.join("keep.txt").display()
        );
        ensure!(
            fs::read(root.join("keep.txt"))? == b"folder contents must survive",
            "Deleting bookmarks changed the referenced folder"
        );
        Ok(())
    })();
    eprintln!("Removing bookmark deletion fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

fn selected_menu_label(session: &Session) -> Result<String> {
    for (row, line) in session.screen.screen().contents().lines().enumerate() {
        let Some(label) = line
            .split('║')
            .nth(1)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let column = line[..line.find(label).unwrap()].chars().count();
        let cell = session
            .screen
            .screen()
            .cell(row as u16, column as u16)
            .unwrap();
        if cell.fgcolor() == vt100::Color::Idx(0)
            && cell.bgcolor() == vt100::Color::Rgb(0, 170, 170)
        {
            return Ok(label.to_owned());
        }
    }
    bail!(
        "No highlighted menu command: {}",
        session.screen.screen().contents()
    )
}

fn menu_labels(session: &mut Session) -> Result<Vec<String>> {
    let mut labels = vec![selected_menu_label(session)?];
    for _ in 0..80 {
        let previous = labels.last().unwrap().clone();
        session.terminal.write_all(b"j")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let next = loop {
            session.pump()?;
            let next = selected_menu_label(session)?;
            if next != previous {
                break next;
            }
            ensure!(Instant::now() < deadline, "Menu cursor did not move");
            thread::sleep(Duration::from_millis(10));
        };
        if next == labels[0] {
            return Ok(labels);
        }
        labels.push(next);
    }
    bail!("Menu did not wrap within the command budget")
}

fn choose_menu_label(session: &mut Session, labels: &[String], prefix: &str) -> Result<()> {
    let index = labels
        .iter()
        .position(|label| label.starts_with(prefix))
        .with_context(|| format!("Menu is missing {prefix:?}: {labels:?}"))?;
    session.terminal.write_all("j".repeat(index).as_bytes())?;
    session.terminal.write_all(b"\r")?;
    Ok(())
}

#[test]
fn command_menu_exposes_local_actions_and_opens_the_ssh_prompt() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-menu-local-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing local menu fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("keep"), b"negative control")?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &root.join("cwd"),
            &path,
            &[("NO_COLOR", std::ffi::OsStr::new(""))],
        )?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[24~")?;
        session.wait_for(start, b"[MENU]")?;
        let labels = menu_labels(&mut session)?;
        for action in [
            "Connect SSH/SFTP",
            "Set directory bookmark",
            "Jump to directory bookmark",
            "Compress",
            "Extract",
            "Permanently delete",
            "Refresh",
            "File information",
            "Select wildcard",
            "Sort by size",
            "Suspend",
        ] {
            ensure!(
                labels.iter().any(|label| label.starts_with(action)),
                "Menu missing {action}: {labels:?}"
            );
        }
        ensure!(
            !labels
                .iter()
                .any(|label| label.starts_with("Synchronize") || label.starts_with("Disconnect")),
            "Disconnected menu offered connected actions"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[F")?;
        session.wait_for(start, b"Suspend")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[H")?;
        session.wait_for(start, b"Copy")?;
        let start = session.output.len();
        choose_menu_label(&mut session, &labels, "Connect SSH/SFTP")?;
        session.wait_for(start, b"SFTP: SSH alias")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading local menu negative control {}",
            root.join("keep").display()
        );
        ensure!(
            fs::read(root.join("keep"))? == b"negative control",
            "Menu changed local files"
        );
        ensure!(
            !root
                .join("home/.local/state/vimdir/connections.yaml")
                .exists(),
            "Cancelled menu connection persisted history"
        );
        Ok(())
    })();
    eprintln!("Removing local menu fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_command_menu_shows_available_actions_and_dispatches_them() -> Result<()> {
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("menu-local");
    let remote = fixture.join("menu-remote");
    eprintln!(
        "Writing menu fixtures {} and {}",
        local.display(),
        remote.display()
    );
    fs::create_dir_all(local.join("home"))?;
    fs::create_dir_all(&remote)?;
    fs::write(remote.join("menu-source.txt"), b"rename payload")?;
    fs::write(remote.join("keep.txt"), b"remote negative control")?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &local.join("cwd"),
        &path,
        &[("NO_COLOR", std::ffi::OsStr::new(""))],
    )?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"menu-source.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[24~")?;
    session.wait_for(start, b"[MENU]")?;
    let labels = menu_labels(&mut session)?;
    for action in [
        "Copy",
        "Rename",
        "Disconnect SSH/SFTP",
        "Set directory bookmark",
        "Jump to directory bookmark",
        "Synchronize",
        "Switch pane",
        "Permanently delete",
        "Refresh",
        "Compress",
        "Extract",
    ] {
        ensure!(
            labels.iter().any(|label| label.starts_with(action)),
            "Remote menu missing {action}: {labels:?}"
        );
    }
    for unavailable in [
        "Move to trash",
        "Shell command",
        "MCD",
        "Edit",
        "Columns",
        "Connect SSH/SFTP",
    ] {
        ensure!(
            !labels.iter().any(|label| label.starts_with(unavailable)),
            "Unavailable remote action {unavailable}: {labels:?}"
        );
    }
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"/menu-source\r")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[24~")?;
    session.wait_for(start, b"[MENU]")?;
    let start = session.output.len();
    choose_menu_label(&mut session, &labels, "Rename")?;
    session.wait_for(start, b"Rename to")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x15menu-renamed.txt\r")?;
    session.wait_remote_complete(start)?;
    eprintln!(
        "Reading menu rename result {}",
        remote.join("menu-renamed.txt").display()
    );
    ensure!(
        fs::read(remote.join("menu-renamed.txt"))? == b"rename payload",
        "Menu rename did not affect the remote file"
    );
    ensure!(
        !remote.join("menu-source.txt").exists(),
        "Menu rename kept the old path"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[24~")?;
    session.wait_for(start, b"[MENU]")?;
    let start = session.output.len();
    choose_menu_label(&mut session, &labels, "Switch pane")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[24~")?;
    session.wait_for(start, b"[MENU]")?;
    let local_labels = menu_labels(&mut session)?;
    ensure!(
        local_labels
            .iter()
            .any(|label| label.starts_with("Shell command")),
        "Local connected menu lost local actions"
    );
    ensure!(
        !local_labels
            .iter()
            .any(|label| label.starts_with("Columns")),
        "Connected menu offered disabled column changes"
    );
    let start = session.output.len();
    choose_menu_label(&mut session, &local_labels, "Disconnect SSH/SFTP")?;
    session.wait_for(start, b"Close remote?")?;
    let start = session.output.len();
    session.terminal.write_all(b"\r")?;
    session.wait_for(start, b"Remote close cancelled")?;
    ensure!(
        session
            .screen
            .screen()
            .contents()
            .contains("menu-renamed.txt"),
        "Cancelling the menu action lost the remote pane"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b[24~")?;
    session.wait_for(start, b"[MENU]")?;
    let start = session.output.len();
    choose_menu_label(&mut session, &local_labels, "Disconnect SSH/SFTP")?;
    session.wait_for(start, b"Close remote?")?;
    let start = session.output.len();
    session.terminal.write_all(b"y\r")?;
    session.wait_for(start, b"SFTP disconnected")?;
    session.finish()?;
    eprintln!(
        "Reading remote menu negative control {}",
        remote.join("keep.txt").display()
    );
    ensure!(
        fs::read(remote.join("keep.txt"))? == b"remote negative control",
        "Menu modified unselected remote file"
    );
    Ok(())
}

#[test]
fn connection_completion_arrows_follow_the_visible_order() -> Result<()> {
    let fixture = test_temp_dir()?.join(format!(
        "vd-connect-arrows-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing connection arrow fixtures {}", fixture.display());
    let history = fixture.join("home/.local/state/vimdir/connections.yaml");
    fs::create_dir_all(history.parent().unwrap())?;
    let targets = ["ops@fermi", "airflow@endu", "twap-ops@gl-dev", "ops@gl-dev"];
    let saved = format!(
        "connections:\n{}",
        targets.map(|target| format!("  - {target}\n")).concat()
    );
    fs::write(&history, &saved)?;
    fs::write(fixture.join("keep"), b"negative control")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &fixture, &fixture.join("cwd"))?;
        session.terminal.write_all(b"s")?;
        wait_connection_text(&mut session, "")?;
        for (keys, expected) in [
            (b"\t".as_slice(), "ops@fermi"),
            (b"\x1b[B".as_slice(), "airflow@endu"),
            (b"\x1b[A".as_slice(), "ops@fermi"),
            (b"\x1b[B".as_slice(), "airflow@endu"),
            (b"\x1b[B".as_slice(), "twap-ops@gl-dev"),
            (b"\x1b[B".as_slice(), "ops@gl-dev"),
            (b"\x1b[A".as_slice(), "twap-ops@gl-dev"),
            (b"\x1b[A".as_slice(), "airflow@endu"),
            (b"\x1b[A".as_slice(), "ops@fermi"),
        ] {
            session.terminal.write_all(keys)?;
            wait_connection_text(&mut session, expected)?;
            let contents = session.screen.screen().contents();
            let list = contents
                .split_once("Recent connections (newest first):")
                .context("Connection list missing")?
                .1;
            let mut remaining = list;
            for target in targets {
                remaining = remaining
                    .split_once(target)
                    .with_context(|| format!("Candidate {target} missing or reordered: {list}"))?
                    .1;
            }
        }
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading unchanged connection fixtures {}",
            fixture.display()
        );
        ensure!(
            fs::read_to_string(&history)? == saved,
            "Navigation changed history"
        );
        ensure!(
            fs::read(fixture.join("keep"))? == b"negative control",
            "Navigation changed local files"
        );
        Ok(())
    })();
    eprintln!("Removing connection arrow fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn connection_prompt_recalls_completes_edits_and_preserves_failed_input() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = test_temp_dir()?.join(format!(
        "vd-connect-prompt-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing connection prompt fixtures {}", fixture.display());
    fs::create_dir(&fixture)?;
    let result = (|| -> Result<()> {
        for case in ["fallback", "xdg"] {
            let root = fixture.join(case);
            let bin = root.join("bin");
            fs::create_dir_all(&bin)?;
            let fallback = root.join("home/.local/state/vimdir/connections.yaml");
            let state = root.join("state");
            let history = if case == "xdg" {
                state.join("vimdir/connections.yaml")
            } else {
                fallback.clone()
            };
            fs::create_dir_all(history.parent().unwrap())?;
            let saved =
                "connections:\n  - storage /new\n  - storage /old\n  - other '/space 한글'\n";
            fs::write(&history, saved)?;
            if case == "xdg" {
                fs::create_dir_all(fallback.parent().unwrap())?;
                fs::write(&fallback, "connections: [wrong-history /must-not-appear]\n")?;
            }
            fs::write(root.join("keep"), b"negative control")?;
            let ssh = bin.join("ssh");
            fs::write(
                &ssh,
                "#!/bin/sh\nlast=\nprevious=\nfor argument do previous=\"$last\"; last=\"$argument\"; done\nprintf '%s' \"$previous\" > \"$CONNECT_RECORD/attempt-host\"\nprintf 'fixture authentication failed\\n' >&2\nexit 42\n",
            )?;
            fs::set_permissions(ssh, fs::Permissions::from_mode(0o700))?;
            let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
                &std::env::var_os("PATH").context("PATH missing")?,
            )))?;
            let mut environment = vec![("CONNECT_RECORD", root.as_os_str())];
            if case == "xdg" {
                environment.push(("XDG_STATE_HOME", state.as_os_str()));
            }
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &root.join("cwd"),
                &path,
                &environment,
            )?;
            let start = session.output.len();
            session.terminal.write_all(b"/keep\rvs")?;
            session.wait_for(start, b"Up/Down: history")?;
            wait_connection_text(&mut session, "")?;
            session.terminal.write_all(b"sto\t")?;
            wait_connection_text(&mut session, "storage /new")?;
            session.terminal.write_all(b"\t")?;
            wait_connection_text(&mut session, "storage /old")?;
            session.terminal.write_all(b"\x1b[Z")?;
            wait_connection_text(&mut session, "storage /new")?;
            session.terminal.write_all(b"\x15oth\x1b[Z")?;
            wait_connection_text(&mut session, "other '/space 한글'")?;
            session.terminal.write_all(b"\x15draft\x1b[A\x1b[A")?;
            wait_connection_text(&mut session, "storage /old")?;
            session.terminal.write_all(b"\x1b[B\x1b[B")?;
            wait_connection_text(&mut session, "draft")?;
            ensure!(
                !root.join("attempt-host").exists(),
                "History navigation connected without Enter"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x15storage 'bad\r")?;
            session.wait_for(start, b"Unclosed quote")?;
            wait_connection_text(&mut session, "storage 'bad")?;
            ensure!(
                !root.join("attempt-host").exists(),
                "Invalid quoting reached SSH"
            );
            let start = session.output.len();
            session.terminal.write_all(b"\x15typo-host\r")?;
            session.wait_for(start, b"Connection failed:")?;
            wait_connection_text(&mut session, "typo-host")?;
            eprintln!(
                "Reading failed SSH attempt {}",
                root.join("attempt-host").display()
            );
            ensure!(
                fs::read_to_string(root.join("attempt-host"))? == "typo-host",
                "Wrong connection attempt"
            );
            // Correct the mistake in place; Home/Delete/End edit the retained input.
            session.terminal.write_all(b"\x1b[H\x1b[3~\x1b[F")?;
            wait_connection_text(&mut session, "ypo-host")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.wait_for(start, b"1 marked")?;
            session.finish()?;
            ensure!(
                fs::read_to_string(&history)? == saved,
                "Cancelled/failed targets entered history"
            );
            ensure!(
                fs::read(root.join("keep"))? == b"negative control",
                "Connection prompt modified local data"
            );
            // A new process must still load the same persisted history.
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &root.join("cwd-again"),
                &path,
                &environment,
            )?;
            session.terminal.write_all(b"s\x1b[A")?;
            wait_connection_text(&mut session, "storage /new")?;
            let start = session.output.len();
            session.terminal.write_all(b"\x1b")?;
            session.wait_for(start, b"[NORMAL]")?;
            session.finish()?;
        }
        Ok(())
    })();
    eprintln!("Removing connection prompt fixtures {}", fixture.display());
    fs::remove_dir_all(&fixture)?;
    result
}

#[test]
fn colon_ssh_opens_the_prompt_and_keeps_invalid_targets_editable_without_saving() -> Result<()> {
    let root = test_temp_dir()?.join(format!("vd-colon-ssh-{}", std::process::id()));
    eprintln!("Writing colon SSH fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("keep.txt"), b"SSH command negative control")?;
    let state = root.join("state");
    let history = state.join("vimdir/connections.yaml");
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let mut session = Session::launch_with_env(
            "/bin/bash",
            &root,
            &root.join("cwd"),
            &path,
            &[("XDG_STATE_HOME", state.as_os_str())],
        )?;
        let start = session.output.len();
        session.terminal.write_all(b":ssh\r")?;
        session.wait_for(start, b"SFTP: SSH alias")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        let start = session.output.len();
        session.terminal.write_all(b":ssh --invalid\r")?;
        session.wait_for(start, b"Connection failed:")?;
        session.wait_for(start, b"Enter an SSH host alias or user@host")?;
        ensure!(
            !history.exists(),
            "Invalid target entered connection history"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x15'broken\r")?;
        session.wait_for(start, b"Unclosed quote")?;
        ensure!(
            !history.exists(),
            "Malformed target entered connection history"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading SSH command negative control {}",
            root.join("keep.txt").display()
        );
        ensure!(
            fs::read(root.join("keep.txt"))? == b"SSH command negative control",
            "Invalid SSH command changed files"
        );
        Ok(())
    })();
    eprintln!("Removing colon SSH fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_connection_history_reconnects_and_rejects_bad_directories() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("connection-local");
    let remote = fixture.join("connection remote");
    let state = local.join("state");
    let history = state.join("vimdir/connections.yaml");
    eprintln!(
        "Writing connection history fixtures {} and {}",
        local.display(),
        remote.display()
    );
    fs::create_dir(&local)?;
    fs::create_dir(&remote)?;
    fs::write(remote.join("remote-marker.txt"), b"remote negative control")?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let environment = [("XDG_STATE_HOME", state.as_os_str())];
    let target = format!("{host} '{}'", remote.display());
    let mut session =
        Session::launch_with_env("/bin/bash", &local, &local.join("cwd"), &path, &environment)?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!(":ssh {host} '{}/does-not-exist'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"Cannot open remote directory")?;
    ensure!(
        !history.exists(),
        "Failed initial directory entered history"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"[NORMAL]")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!(":ssh {target}\r").as_bytes())?;
    session.wait_for(start, b"remote-marker.txt")?;
    eprintln!(
        "Reading persisted successful connection {}",
        history.display()
    );
    let saved = fs::read_to_string(&history)?;
    let parsed: std::collections::BTreeMap<String, Vec<String>> = serde_saphyr::from_str(&saved)?;
    ensure!(
        parsed["connections"].len() == 1,
        "Success not saved exactly once"
    );
    let words = shlex::split(&parsed["connections"][0]).context("Invalid saved quoting")?;
    ensure!(
        words == [host.clone(), remote.display().to_string()],
        "Wrong saved destination"
    );
    ensure!(
        fs::metadata(&history)?.permissions().mode() & 0o777 == 0o600,
        "History is not private"
    );
    // Both pane contexts must preserve the existing connection on :ssh.
    for switch in [b"".as_slice(), b"\t"] {
        let start = session.output.len();
        session.terminal.write_all(switch)?;
        session
            .terminal
            .write_all(format!(":ssh {target}\r").as_bytes())?;
        session.wait_for(start, b"Already connected")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"remote-marker.txt")?;
        ensure!(
            fs::read_to_string(&history)? == saved,
            "Rejected connection altered history"
        );
    }
    session.finish()?;
    // Complete/reconnect from a fresh process without retyping the remote path.
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &local.join("cwd-again"),
        &path,
        &environment,
    )?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!(":ssh\r{host}\t\r").as_bytes())?;
    session.wait_for(start, b"remote-marker.txt")?;
    ensure!(
        fs::read_to_string(&history)? == saved,
        "Repeated successful connection was duplicated"
    );
    ensure!(
        fs::read(remote.join("remote-marker.txt"))? == b"remote negative control",
        "Reconnecting modified remote data"
    );
    session.finish()?;
    Ok(())
}
