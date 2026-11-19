use super::*;

#[test]
fn recursive_find_zero_hits_warns_with_one_ok_button_and_can_be_dismissed() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-find-no-hits-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing zero-hit find fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::write(root.join("keep.txt"), b"negative control")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
        for dismiss in [b"\r".as_slice(), b" ", b"\x1b"] {
            let start = session.output.len();
            session.terminal.write_all(b":fd *.missing\r")?;
            session.wait_for(start, b"No hits found.")?;
            let screen = session.screen.screen().contents();
            ensure!(
                screen.matches("[ OK ]").count() == 1 && !screen.contains("[ Cancel ]"),
                "Zero-hit warning did not have exactly one OK button: {screen}"
            );
            wait_for_hidden_edit_cursor(&mut session)?;
            let start = session.output.len();
            session.terminal.write_all(b"\tD")?;
            session.wait_for(start, b"No hits found.")?;
            ensure!(
                session.screen.screen().contents().contains("[WARNING]"),
                "Warning let unrelated keys invoke a file action"
            );
            let start = session.output.len();
            session.terminal.write_all(dismiss)?;
            session.wait_for(start, b"[NORMAL]")?;
            wait_for_fresh_listing_ready(&mut session, start)?;
            ensure!(
                !session
                    .screen
                    .screen()
                    .contents()
                    .contains("No hits found."),
                "OK did not dismiss the warning"
            );
        }
        ensure!(
            session.screen.screen().contents().contains("keep.txt")
                && !session.screen.screen().contents().contains("Relative path"),
            "Acknowledging no hits left an empty find view"
        );
        find(&mut session, "keep.txt")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("No hits found."),
            "A matching query showed a no-hit warning"
        );
        let start = session.output.len();
        session.terminal.write_all(b":fd *.missing\r")?;
        session.wait_for(start, b"No hits found.")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"[NORMAL]")?;
        wait_for_fresh_listing_ready(&mut session, start)?;
        // Further polling must not reopen the acknowledged warning.
        let start = session.output.len();
        session.terminal.write_all(b"j")?;
        session.wait_for(start, b"[NORMAL]")?;
        wait_for_fresh_listing_ready(&mut session, start)?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("No hits found."),
            "Warning reopened after acknowledgement"
        );
        session.finish()?;
        eprintln!(
            "Reading zero-hit negative control {}",
            root.join("keep.txt").display()
        );
        ensure!(
            fs::read(root.join("keep.txt"))? == b"negative control",
            "No-hit warning modified files"
        );
        Ok(())
    })();
    eprintln!("Removing zero-hit find fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

fn remote_complete(session: &mut Session, start: usize) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut acknowledged = false;
    loop {
        session.pump()?;
        let text = session.screen.screen().contents();
        if !acknowledged && text.contains("[WARNING]") && text.contains("No hits found.") {
            session.terminal.write_all(b"\r")?;
            acknowledged = true;
        }
        if session.output.len() > start
            && ((acknowledged
                && text.contains("[NORMAL]")
                && !text.contains("reading directory")
                && !text.contains("reading dir "))
                || (text.contains("[FIND]")
                    && text.contains("Find complete")
                    && text
                        .lines()
                        .rev()
                        .nth(1)
                        .is_some_and(|line| line.contains("Remote operation complete"))))
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Remote find operation did not finish: {text}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn find(session: &mut Session, pattern: &str) -> Result<()> {
    let start = session.output.len();
    session
        .terminal
        .write_all(format!(":fd {pattern}\r").as_bytes())?;
    wait_for_find_ready(session, pattern, start)
}

fn wait_for_find_ready(session: &mut Session, pattern: &str, start: usize) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut acknowledged = false;
    loop {
        session.pump()?;
        let text = session.screen.screen().contents();
        if !acknowledged && text.contains("[WARNING]") && text.contains("No hits found.") {
            session.terminal.write_all(b"\r")?;
            acknowledged = true;
        }
        if session.output.len() > start
            && ((acknowledged
                && text.contains("[NORMAL]")
                && !text.contains("reading directory")
                && !text.contains("reading dir "))
                || (text.contains(&format!("Find {pattern} under"))
                    && text.contains("Find complete")
                    && text.contains("[FIND]")))
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Find did not finish {pattern:?}: {text}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn destination(session: &mut Session, key: u8, path: &Path) -> Result<()> {
    let pattern = session
        .screen
        .screen()
        .contents()
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("Find ")
                .and_then(|line| line.split_once(" under"))
                .map(|(pattern, _)| pattern.to_string())
        })
        .context("Find header missing")?;
    let start = session.output.len();
    session.terminal.write_all(&[key])?;
    session.wait_for(start, b"to directory")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("\x15{}\r", path.display()).as_bytes())?;
    session.wait_for(start, b"Done")?;
    wait_for_find_ready(session, &pattern, start)
}

#[test]
fn recursive_find_menu_globs_preview_reveal_and_restore_directory_state() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = test_temp_dir()?.join(format!(
        "vd-find-ui-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing recursive find UI fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    fs::create_dir_all(root.join("src/deep"))?;
    fs::create_dir(root.join(".hidden"))?;
    for (name, payload) in [
        ("src/alpha.RS", "alpha payload"),
        ("src/deep/bravo.rs", "bravo payload"),
        (".hidden/secret.rs", "hidden payload"),
        ("keep.txt", "negative control"),
    ] {
        fs::write(root.join(name), payload)?;
    }
    symlink(&root, root.join("src/loop"))?;
    let pager = root.join("pager");
    fs::write(
        &pager,
        format!(
            "#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n",
            root.join("preview-path").display()
        ),
    )?;
    fs::set_permissions(&pager, fs::Permissions::from_mode(0o700))?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let environment = [
            ("PAGER", pager.as_os_str()),
            ("NO_COLOR", std::ffi::OsStr::new("")),
        ];
        let mut session =
            Session::launch_with_env("/bin/bash", &root, &root.join("cwd"), &path, &environment)?;
        let start = session.output.len();
        session.terminal.write_all(b"/keep\r ")?;
        session.wait_for(start, b"1 marked")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[24~")?;
        session.wait_for(start, b"[MENU]")?;
        let labels = menu_labels(&mut session)?;
        choose_menu_label(&mut session, &labels, "Recursive find")?;
        wait_for_edit_cursor(&mut session, "fd ")?;
        let start = session.output.len();
        session.terminal.write_all(b"*.rs\r")?;
        wait_for_find_ready(&mut session, "*.rs", start)?;
        ensure!(
            session.screen.screen().contents().contains("src/alpha.RS")
                && session
                    .screen
                    .screen()
                    .contents()
                    .contains("src/deep/bravo.rs"),
            "Find did not show relative paths"
        );
        ensure!(
            !session.screen.screen().contents().contains("secret.rs"),
            "Hidden directory was searched by default"
        );
        session.terminal.write_all(b"gg")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1bOR")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !root.join("preview-path").exists() {
            session.pump()?;
            ensure!(Instant::now() < deadline, "Find never invoked the preview");
            thread::sleep(Duration::from_millis(10));
        }
        wait_for_find_ready(&mut session, "*.rs", start)?;
        eprintln!(
            "Reading recursive preview argument {}",
            root.join("preview-path").display()
        );
        ensure!(
            fs::read_to_string(root.join("preview-path"))?
                == root.join("src/alpha.RS").to_str().unwrap(),
            "Preview used a display label instead of the real hit"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.wait_for(start, b"1 marked")?;
        find(&mut session, "src/**/*.rs")?;
        let start = session.output.len();
        session.terminal.write_all(b"gg\r")?;
        session.wait_for(
            start,
            format!("Path {}", root.join("src").display()).as_bytes(),
        )?;
        session.rename_current("revealed.rs")?;
        eprintln!(
            "Reading revealed hit {}",
            root.join("src/revealed.rs").display()
        );
        ensure!(
            fs::read(root.join("src/revealed.rs"))? == b"alpha payload"
                && !root.join("src/alpha.RS").exists(),
            "Enter did not reveal and highlight the real hit"
        );
        let start = session.output.len();
        session.terminal.write_all(b":fd [bad\r")?;
        session.wait_for(start, b"Unclosed")?;
        wait_for_edit_cursor(&mut session, "fd [bad")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        session.finish()?;
        eprintln!(
            "Reading recursive find negative controls {}",
            root.display()
        );
        ensure!(
            fs::read(root.join("keep.txt"))? == b"negative control"
                && fs::read(root.join(".hidden/secret.rs"))? == b"hidden payload",
            "Find altered unrelated files"
        );
        Ok(())
    })();
    eprintln!("Removing recursive find UI fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn recursive_find_file_actions_use_full_paths_and_reject_ambiguous_batches() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-find-actions-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing recursive find action fixtures {}", root.display());
    let source = root.join("source");
    let target = root.join("destination");
    for directory in [
        source.join("home"),
        source.join("a"),
        source.join("b"),
        target.clone(),
    ] {
        fs::create_dir_all(directory)?;
    }
    for name in [
        "a/same.txt",
        "b/same.txt",
        "a/copy.log",
        "b/move.log",
        "a/rename.log",
        "b/delete.log",
        "a/aaa.log",
        "b/zzz.log",
        "keep.txt",
    ] {
        fs::write(source.join(name), name.as_bytes())?;
    }
    fs::write(target.join("zzz.log"), b"existing destination")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &source, &root.join("cwd"))?;
        find(&mut session, "same.txt")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x01M")?;
        session.wait_for(start, b"Move to directory")?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!("\x15{}\r", target.display()).as_bytes())?;
        session.wait_for(start, b"Duplicate destination filename")?;
        ensure!(
            source.join("a/same.txt").exists()
                && source.join("b/same.txt").exists()
                && !target.join("same.txt").exists(),
            "Ambiguous move made partial changes"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Find complete")?;
        // Starting a replacement query must not retain marks from its predecessor.
        find(&mut session, "copy.log")?;
        destination(&mut session, b'c', &target)?;
        eprintln!(
            "Reading recursive copy result {}",
            target.join("copy.log").display()
        );
        ensure!(
            fs::read(target.join("copy.log"))? == b"a/copy.log"
                && source.join("a/copy.log").exists(),
            "Find copy used an incorrect source"
        );
        find(&mut session, "move.log")?;
        destination(&mut session, b'M', &target)?;
        ensure!(
            fs::read(target.join("move.log"))? == b"b/move.log"
                && !source.join("b/move.log").exists(),
            "Find move used an incorrect source"
        );
        find(&mut session, "rename.log")?;
        let start = session.output.len();
        session.terminal.write_all(b"r\x15renamed.log\r")?;
        session.wait_for(start, b"Done")?;
        wait_for_find_ready(&mut session, "rename.log", start)?;
        ensure!(
            fs::read(source.join("a/renamed.log"))? == b"a/rename.log"
                && !source.join("renamed.log").exists(),
            "Find rename did not stay in the hit's parent"
        );
        find(&mut session, "delete.log")?;
        let start = session.output.len();
        session.terminal.write_all(b"D")?;
        session.wait_for(start, b"Permanently delete")?;
        ensure!(
            source.join("b/delete.log").exists(),
            "Find deleted before confirmation"
        );
        let start = session.output.len();
        session.terminal.write_all(b"y\r")?;
        wait_for_find_ready(&mut session, "delete.log", start)?;
        ensure!(
            !source.join("b/delete.log").exists(),
            "Find delete missed the real path"
        );
        find(&mut session, "a/**")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x01D")?;
        session.wait_for(start, b"Selection overlaps")?;
        ensure!(
            source.join("a/copy.log").exists() && source.join("a/renamed.log").exists(),
            "Overlapping delete selection was applied"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Find complete")?;
        find(&mut session, "[az]*.log")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x01c")?;
        session.wait_for(start, b"Copy to directory")?;
        let start = session.output.len();
        session
            .terminal
            .write_all(format!("\x15{}\r", target.display()).as_bytes())?;
        session.wait_for(start, b"Destination already exists")?;
        eprintln!(
            "Reading recursive batch negative controls {}",
            target.display()
        );
        ensure!(
            !target.join("aaa.log").exists()
                && fs::read(target.join("zzz.log"))? == b"existing destination",
            "Destination preflight allowed partial copying"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Find complete")?;
        session.finish()?;
        ensure!(
            fs::read(source.join("keep.txt"))? == b"keep.txt",
            "Find actions changed unselected data"
        );
        Ok(())
    })();
    eprintln!("Removing recursive find action fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
fn recursive_find_cancels_blocked_reads_rejects_actions_and_reports_unreadable_paths() -> Result<()>
{
    use std::os::unix::fs::PermissionsExt;
    let root = test_temp_dir()?.join(format!(
        "vd-find-cancel-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!(
        "Writing recursive find cancellation fixtures {}",
        root.display()
    );
    fs::create_dir_all(root.join("home"))?;
    let slow = root.join("gate");
    fs::create_dir(&slow)?;
    fs::write(root.join("root.hit"), b"root negative control")?;
    fs::write(slow.join("late.hit"), b"late negative control")?;
    let library = root.join("slow.so");
    let shim = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/slow_directory.c");
    eprintln!("Reading slow directory shim {}", shim.display());
    ensure!(
        Command::new("cc")
            .args(["-shared", "-fPIC", "-o"])
            .arg(&library)
            .arg(&shim)
            .arg("-ldl")
            .status()?
            .success(),
        "Could not build slow directory gate"
    );
    let entered = root.join("entered");
    let release = root.join("release");
    let denied = root.join("denied");
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        let environment = [
            ("LD_PRELOAD", library.as_os_str()),
            ("VIMDIR_PROBE_SLOW_DIR", slow.as_os_str()),
            ("VIMDIR_PROBE_ENTERED", entered.as_os_str()),
            ("VIMDIR_PROBE_RELEASE", release.as_os_str()),
            ("NO_COLOR", std::ffi::OsStr::new("")),
        ];
        let mut session =
            Session::launch_with_env("/bin/bash", &root, &root.join("cwd"), &path, &environment)?;
        let start = session.output.len();
        session.terminal.write_all(b":fd *.hit\r")?;
        session.wait_for(start, b"Find scanning")?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !entered.exists() {
            session.pump()?;
            ensure!(
                Instant::now() < deadline,
                "Find never entered the slow directory; cancellation check would be vacuous"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let start = session.output.len();
        session.terminal.write_all(b"c")?;
        session.wait_for(start, b"Find is scanning")?;
        ensure!(
            !session
                .screen
                .screen()
                .contents()
                .contains("Copy to directory"),
            "File actions were enabled during scanning"
        );
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Find stopped")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"[NORMAL]")?;
        eprintln!("Releasing slow find fixture {}", release.display());
        fs::write(&release, b"release")?;
        find(&mut session, "late.hit")?;
        ensure!(
            session.screen.screen().contents().contains("gate/late.hit")
                && !session.screen.screen().contents().contains("root.hit"),
            "Canceled scan published stale results"
        );
        fs::create_dir(&denied)?;
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o0))?;
        let start = session.output.len();
        session.terminal.write_all(b":fd *.hit\r")?;
        session.wait_for(start, b"Find incomplete")?;
        let start = session.output.len();
        session.terminal.write_all(b"\x1b[24~")?;
        session.wait_for(start, b"[MENU]")?;
        let labels = menu_labels(&mut session)?;
        choose_menu_label(&mut session, &labels, "Find errors")?;
        let start = session.output.len();
        session.wait_for(0, b"Recursive find errors")?;
        ensure!(
            session.screen.screen().contents().contains("denied"),
            "Unreadable path was hidden from error details"
        );
        session.terminal.write_all(b"\x1b")?;
        session.wait_for(start, b"Find incomplete")?;
        session.finish()?;
        eprintln!("Reading canceled find negative controls {}", root.display());
        ensure!(
            fs::read(root.join("root.hit"))? == b"root negative control"
                && fs::read(slow.join("late.hit"))? == b"late negative control",
            "Canceled find modified source data"
        );
        Ok(())
    })();
    fs::write(&release, b"release")?;
    if denied.exists() {
        fs::set_permissions(&denied, fs::Permissions::from_mode(0o700))?;
    }
    eprintln!(
        "Removing recursive find cancellation fixtures {}",
        root.display()
    );
    fs::remove_dir_all(root)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py"]
fn sftp_remote_recursive_find_supports_globs_and_full_path_file_operations() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("find-local");
    let remote = fixture.join("find-remote");
    let target = fixture.join("find-destination");
    eprintln!(
        "Writing SSH recursive find fixtures {} and {}",
        local.display(),
        remote.display()
    );
    for directory in [
        local.join("home"),
        local.join("deep"),
        remote.join("a"),
        remote.join("b"),
        remote.join(".hidden"),
        target.clone(),
    ] {
        fs::create_dir_all(directory)?;
    }
    fs::write(local.join("deep/upload.log"), b"nested upload")?;
    fs::write(local.join("local-keep.txt"), b"local negative control")?;
    for name in [
        "a/one.LOG",
        "b/two.log",
        "a/same.txt",
        "b/same.txt",
        ".hidden/secret.log",
    ] {
        fs::write(remote.join(name), name.as_bytes())?;
    }
    symlink(&remote, remote.join("a/loop"))?;
    symlink(remote.join("missing"), remote.join("broken.log"))?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let mut session = Session::launch_with_path("/bin/bash", &local, &local.join("cwd"), &path)?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"broken.log")?;
    find(&mut session, "*.log")?;
    ensure!(
        session.screen.screen().contents().contains("a/one.LOG")
            && session.screen.screen().contents().contains("b/two.log")
            && session.screen.screen().contents().contains("broken.log@"),
        "SSH find omitted paths or broken links"
    );
    ensure!(
        !session.screen.screen().contents().contains("secret.log"),
        "SSH find descended into hidden directories"
    );
    find(&mut session, "same.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"\x01c")?;
    session.wait_for(start, b"Duplicate destination filename")?;
    ensure!(
        !local.join("same.txt").exists(),
        "SSH duplicate batch changed destination"
    );
    let start = session.output.len();
    session.terminal.write_all(b"\x1b")?;
    session.wait_for(start, b"Find complete")?;
    find(&mut session, "a/**/*.log")?;
    let start = session.output.len();
    session.terminal.write_all(b"c\r")?;
    session.wait_for(start, b"Copy confirmation")?;
    ensure!(
        !local.join("one.LOG").exists(),
        "Find download skipped confirmation"
    );
    session.terminal.write_all(b"y\r")?;
    remote_complete(&mut session, start)?;
    ensure!(
        fs::read(local.join("one.LOG"))? == b"a/one.LOG" && remote.join("a/one.LOG").exists(),
        "Find download used the wrong source"
    );
    find(&mut session, "two.log")?;
    let start = session.output.len();
    session.terminal.write_all(b"M")?;
    session.wait_for(start, b"Move to directory")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("\x15{}\r", target.display()).as_bytes())?;
    remote_complete(&mut session, start)?;
    ensure!(
        fs::read(target.join("two.log"))? == b"b/two.log" && !remote.join("b/two.log").exists(),
        "Remote find move used an incorrect source"
    );
    find(&mut session, "same.txt")?;
    session.terminal.write_all(b"gg")?;
    let start = session.output.len();
    session.terminal.write_all(b"r\x15renamed.txt\r")?;
    remote_complete(&mut session, start)?;
    ensure!(
        fs::read(remote.join("a/renamed.txt"))? == b"a/same.txt"
            && !remote.join("renamed.txt").exists(),
        "SSH find rename escaped the source's parent"
    );
    find(&mut session, "renamed.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b"Dy\r")?;
    remote_complete(&mut session, start)?;
    ensure!(
        !remote.join("a/renamed.txt").exists() && remote.join("b/same.txt").exists(),
        "SSH find delete changed unselected data"
    );
    let denied = remote.join("denied");
    fs::create_dir(&denied)?;
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o0))?;
    let start = session.output.len();
    session.terminal.write_all(b":fd *.log\r")?;
    session.wait_for(start, b"Find incomplete")?;
    fs::set_permissions(&denied, fs::Permissions::from_mode(0o700))?;
    let start = session.output.len();
    session.terminal.write_all(b"\t")?;
    session.wait_for(start, b"[NORMAL]")?;
    find(&mut session, "upload.log")?;
    let start = session.output.len();
    session.terminal.write_all(b"c")?;
    session.wait_for(start, b"Copy to remote directory")?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("\x15{}\r", target.display()).as_bytes())?;
    session.wait_for(start, b"Copy confirmation")?;
    session.terminal.write_all(b"y\r")?;
    remote_complete(&mut session, start)?;
    eprintln!(
        "Reading recursive upload and negative controls {}",
        target.display()
    );
    ensure!(
        fs::read(target.join("upload.log"))? == b"nested upload"
            && fs::read(local.join("deep/upload.log"))? == b"nested upload",
        "Find upload used a display path"
    );
    ensure!(
        fs::read(local.join("local-keep.txt"))? == b"local negative control"
            && fs::read(remote.join(".hidden/secret.log"))? == b".hidden/secret.log",
        "Find operations changed negative controls"
    );
    session.finish()
}

#[test]
fn recursive_find_labels_capped_results_and_reveals_hits_beyond_the_directory_cap() -> Result<()> {
    let root = test_temp_dir()?.join(format!(
        "vd-find-cap-ui-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    eprintln!("Writing capped find fixtures {}", root.display());
    fs::create_dir_all(root.join("home"))?;
    for index in 0..5001 {
        fs::write(root.join(format!("hit-{index:05}.hit")), b"ordinary hit")?;
    }
    fs::write(root.join("zz-special.hit"), b"beyond normal cap")?;
    let result = (|| -> Result<()> {
        let mut session = Session::launch("/bin/bash", &root, &root.join("cwd"))?;
        // The footer can precede the asynchronous initial listing. Logging no
        // longer adds startup writes that happened to hide this race.
        wait_for_fresh_listing_ready(&mut session, 0)?;
        let start = session.output.len();
        session.terminal.write_all(b":fd *.hit\r")?;
        session.wait_for(start, b"Find LIMIT 5000")?;
        ensure!(
            !session.screen.screen().contents().contains("Find complete"),
            "Capped find claimed completeness"
        );
        find(&mut session, "zz-special.hit")?;
        let start = session.output.len();
        session.terminal.write_all(b"\r")?;
        session.wait_for(start, b"[NORMAL]")?;
        wait_for_fresh_listing_ready(&mut session, start)?;
        session.rename_current("revealed.txt")?;
        eprintln!(
            "Reading capped reveal result {}",
            root.join("revealed.txt").display()
        );
        ensure!(
            fs::read(root.join("revealed.txt"))? == b"beyond normal cap"
                && !root.join("zz-special.hit").exists(),
            "Reveal lost the hit outside the ordinary listing cap"
        );
        ensure!(
            fs::read(root.join("hit-00000.hit"))? == b"ordinary hit",
            "Capped reveal selected an unrelated file"
        );
        session.finish()
    })();
    eprintln!("Removing capped find fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}
