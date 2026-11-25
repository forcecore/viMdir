use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

const RULES: &str = "di=01;34:ln=01;36:or=33:ex=01;32:*.zip=01;31:*.jpg=35:*.txt=38;5;130";
const NAMES: &[&str] = &[
    "0-dangling",
    "a-folder",
    "plain",
    ".hidden",
    "run",
    "link",
    "archive.zip",
    "photo.jpg",
    "note.txt",
];

fn fixtures(root: &Path) -> Result<()> {
    eprintln!("Writing browser color fixtures {}", root.display());
    fs::create_dir_all(root.join("a-folder"))?;
    for name in [
        "plain",
        ".hidden",
        "run",
        "archive.zip",
        "photo.jpg",
        "note.txt",
        "zz-cursor",
    ] {
        fs::write(root.join(name), b"color negative control")?;
    }
    fs::set_permissions(root.join("run"), fs::Permissions::from_mode(0o755))?;
    symlink("plain", root.join("link"))?;
    symlink("missing-target", root.join("0-dangling"))?;
    Ok(())
}

fn compare_with_ls(session: &mut Session, root: &Path, rules: &str) -> Result<()> {
    for name in NAMES {
        eprintln!("Reading ls color for {}", root.join(name).display());
        let output = Command::new("ls")
            .args(["--color=always", "-d", "--", name])
            .current_dir(root)
            .env("LS_COLORS", rules)
            .output()?;
        ensure!(output.status.success(), "ls failed: {:?}", output.stderr);
        let mut parser = vt100::Parser::new(2.try_into().unwrap(), 100.try_into().unwrap(), 0);
        parser.process(&output.stdout);
        let cell = parser.screen().cell(0, 0).context("Missing ls cell")?;
        let expected = (cell.fgcolor(), cell.bgcolor());
        ensure!(
            session.colors_for(name)? == expected,
            "Color for {name} differs from ls: actual={:?}, expected={expected:?}",
            session.colors_for(name)?
        );
    }
    ensure!(
        session.colors_for("plain")? == (vt100::Color::Default, vt100::Color::Default),
        "Normal file does not use terminal defaults"
    );
    let blank = session
        .screen
        .screen()
        .cell(18, 10)
        .context("Missing browser background cell")?;
    ensure!(
        blank.contents().trim().is_empty() && blank.bgcolor() == vt100::Color::Default,
        "Empty browser space does not use the terminal background"
    );
    Ok(())
}

fn assert_grouped_order(session: &Session, expected: &[&str]) -> Result<()> {
    let screen = session.screen.screen().contents();
    let mut previous = None;
    for name in expected {
        let index = screen
            .find(name)
            .with_context(|| format!("Missing {name}: {screen}"))?;
        ensure!(
            previous.is_none_or(|previous| previous < index),
            "Listing does not follow {expected:?}: {screen}"
        );
        previous = Some(index);
    }
    Ok(())
}

fn check_symlink_sort(session: &mut Session) -> Result<()> {
    assert_grouped_order(
        session,
        &["0-dangling@", "a-folder/", "link@", ".hidden", "plain"],
    )?;

    let start = session.output.len();
    session.terminal.write_all(b"\x1b-")?;
    session.wait_for(start, "Name ↓".as_bytes())?;
    wait_for_fresh_listing_ready(session, start)?;
    assert_grouped_order(
        session,
        &["link@", "a-folder/", "0-dangling@", "plain", ".hidden"],
    )?;

    let start = session.output.len();
    session.terminal.write_all(b"\x1b-")?;
    session.wait_for(start, "Name ↑".as_bytes())?;
    wait_for_fresh_listing_ready(session, start)
}

fn listing_ready(session: &mut Session, start: usize) -> Result<()> {
    wait_for_fresh_listing_ready(session, start)?;
    let start = session.output.len();
    session.terminal.write_all(b"G")?;
    session.wait_for(start, b"zz-cursor")?;
    // Wait for the cursor repaint, rather than matching an earlier filename frame.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.pump()?;
        let text = session.screen.screen().contents();
        if text
            .lines()
            .rev()
            .nth(1)
            .is_some_and(|line| line.trim_end().ends_with("zz-cursor"))
        {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Cursor did not move to zz-cursor: {text}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn browser_colors_follow_ls_and_terminal_defaults_in_normal_and_recursive_views() -> Result<()> {
    let root = test_temp_dir()?.join(format!("vd-colors-{}", std::process::id()));
    fixtures(&root)?;
    let result = (|| -> Result<()> {
        let path = std::env::var_os("PATH").context("PATH missing")?;
        for rules in [RULES, ""] {
            let mut session = Session::launch_with_env(
                "/bin/bash",
                &root,
                &root.join("cwd"),
                &path,
                &[
                    ("LS_COLORS", std::ffi::OsStr::new(rules)),
                    ("NO_COLOR", std::ffi::OsStr::new("")),
                ],
            )?;
            let start = session.output.len();
            session.terminal.write_all(b".")?;
            listing_ready(&mut session, start)?;
            compare_with_ls(&mut session, &root, rules)?;
            check_symlink_sort(&mut session)?;
            let start = session.output.len();
            session.terminal.write_all(b":fd *\r")?;
            session.wait_for(start, b"Find complete")?;
            listing_ready(&mut session, start)?;
            compare_with_ls(&mut session, &root, rules)?;
            session.finish()?;
        }
        eprintln!(
            "Reading browser color negative control {}",
            root.join("plain").display()
        );
        ensure!(
            fs::read(root.join("plain"))? == b"color negative control",
            "Color rendering modified a file"
        );
        Ok(())
    })();
    eprintln!("Removing browser color fixtures {}", root.display());
    fs::remove_dir_all(root)?;
    result
}

#[test]
#[ignore = "Run through tests/sftp_e2e.py or tests/sftp_localhost.py"]
fn sftp_remote_browser_colors_match_ls_in_directory_and_recursive_views() -> Result<()> {
    let fixture =
        PathBuf::from(std::env::var_os("VIMDIR_SFTP_FIXTURE").context("Use an SFTP test runner")?);
    let host = std::env::var("VIMDIR_SFTP_TEST_HOST").unwrap_or_else(|_| "vimdir-e2e".into());
    let local = fixture.join("colors-local");
    let remote = fixture.join("colors-remote");
    fixtures(&remote)?;
    eprintln!("Writing local browser directory {}", local.display());
    fs::create_dir_all(local.join("home"))?;
    let path = std::env::join_paths(std::iter::once(fixture.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").context("PATH missing")?),
    ))?;
    let mut session = Session::launch_with_env(
        "/bin/bash",
        &local,
        &local.join("cwd"),
        &path,
        &[
            ("LS_COLORS", std::ffi::OsStr::new(RULES)),
            ("NO_COLOR", std::ffi::OsStr::new("")),
        ],
    )?;
    let start = session.output.len();
    session
        .terminal
        .write_all(format!("s{host} '{}'\r", remote.display()).as_bytes())?;
    session.wait_for(start, b"note.txt")?;
    let start = session.output.len();
    session.terminal.write_all(b".")?;
    listing_ready(&mut session, start)?;
    compare_with_ls(&mut session, &remote, RULES)?;
    check_symlink_sort(&mut session)?;
    let start = session.output.len();
    session.terminal.write_all(b":fd *\r")?;
    session.wait_for(start, b"Find complete")?;
    listing_ready(&mut session, start)?;
    compare_with_ls(&mut session, &remote, RULES)?;
    session.finish()?;
    eprintln!(
        "Reading remote browser negative control {}",
        remote.join("plain").display()
    );
    ensure!(
        fs::read(remote.join("plain"))? == b"color negative control",
        "Remote color rendering modified a file"
    );
    Ok(())
}
