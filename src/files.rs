use anyhow::{Context, Result, bail};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::SystemTime,
};

static LOG: Mutex<Option<File>> = Mutex::new(None);

pub fn init_log() -> Result<PathBuf> {
    let path = std::env::temp_dir().join(format!(
        "vimdir-{}-{}-{}.log",
        unsafe { libc::getuid() },
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    *LOG.lock().unwrap() = Some(file);
    trace("WRITE log", &path)?;
    Ok(path)
}

pub fn trace(action: &str, path: &Path) -> Result<()> {
    if let Some(file) = LOG.lock().unwrap().as_mut() {
        writeln!(
            file,
            "{} {action} {path:?}",
            chrono::Local::now().format("%F %T")
        )?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub folded_name: String,
    pub directory: bool,
    pub link: bool,
    pub executable: bool,
    pub size_bytes: u64,
    pub modified: SystemTime,
    pub parent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    Name,
    Extension,
    Size,
    Modified,
}

pub const ENTRY_LIMIT: usize = 5_000;

pub struct Listing {
    pub path: PathBuf,
    pub entries: Vec<Entry>,
    pub limited: bool,
}

/// Resolve navigation dots lexically, retaining symlink names just like `cd -L`.
/// This is for browsing paths; mutation safety checks still canonicalize paths.
pub fn logical_path(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        bail!("Directory path must be absolute: {}", path.display());
    }
    let mut logical = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                logical.pop();
            }
            Component::CurDir => {}
            other => logical.push(other.as_os_str()),
        }
    }
    Ok(logical)
}

pub fn current_directory() -> Result<PathBuf> {
    let physical = std::env::current_dir()?;
    let Some(pwd) = std::env::var_os("PWD").map(PathBuf::from) else {
        return Ok(physical);
    };
    // PWD is advisory shell state. Trust its spelling only if it names our actual cwd.
    trace("READ shell PWD", &pwd)?;
    if pwd.is_absolute() {
        let logical = logical_path(&pwd)?;
        if fs::canonicalize(&logical).is_ok_and(|p| p == physical) {
            return Ok(logical);
        }
    }
    trace("IGNORE stale shell PWD", &pwd)?;
    Ok(physical)
}

pub fn list(
    path: &Path,
    hidden: bool,
    sort: Sort,
    reverse: bool,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Listing> {
    trace("READ directory", path)?;
    let logical = logical_path(path)?;
    let path = logical.as_path();
    let mut entries = Vec::new();
    let mut limited = false;
    let pattern = query.to_lowercase();
    if cancelled() {
        bail!("Directory read cancelled");
    }
    let mut items = fs::read_dir(path).with_context(|| format!("Read {}", path.display()))?;
    loop {
        if cancelled() {
            bail!("Directory read cancelled");
        }
        let Some(item) = items.next() else {
            break;
        };
        let item = item?;
        let name = item.file_name().to_string_lossy().into_owned();
        if (!hidden && name.starts_with('.')) || !name.to_lowercase().contains(&pattern) {
            continue;
        }
        let meta = fs::symlink_metadata(item.path())?;
        let link = meta.is_symlink();
        // A broken link is still an entry. Only follow links to identify navigable directories.
        let directory = meta.is_dir() || (link && item.path().is_dir());
        entries.push(Entry {
            path: item.path(),
            folded_name: name.to_lowercase(),
            name,
            directory,
            link,
            executable: meta.permissions().mode() & 0o111 != 0,
            size_bytes: meta.len(),
            modified: meta.modified()?,
            parent: false,
        });
        if entries.len() == ENTRY_LIMIT {
            limited = true;
            break;
        }
    }
    entries.sort_by(|a, b| {
        b.directory.cmp(&a.directory).then_with(|| {
            let order = match sort {
                Sort::Name => a.folded_name.cmp(&b.folded_name),
                Sort::Extension => a.path.extension().cmp(&b.path.extension()),
                Sort::Size => a.size_bytes.cmp(&b.size_bytes),
                Sort::Modified => a.modified.cmp(&b.modified),
            }
            .then_with(|| a.path.cmp(&b.path));
            if reverse { order.reverse() } else { order }
        })
    });
    if let Some(parent) = path.parent() {
        entries.insert(
            0,
            Entry {
                path: parent.to_path_buf(),
                name: "..".into(),
                folded_name: "..".into(),
                directory: true,
                link: false,
                executable: false,
                size_bytes: 0,
                modified: SystemTime::UNIX_EPOCH,
                parent: true,
            },
        );
    }
    Ok(Listing {
        path: logical,
        entries,
        limited,
    })
}

pub fn copy(source: &Path, target: &Path) -> Result<()> {
    trace("READ copy source", source)?;
    trace("WRITE copy target", target)?;
    let meta = fs::symlink_metadata(source)?;
    if meta.is_symlink() {
        symlink(fs::read_link(source)?, target)?;
    } else if meta.is_dir() {
        fs::create_dir(target)?;
        for child in fs::read_dir(source)? {
            let child = child?;
            copy(&child.path(), &target.join(child.file_name()))?;
        }
        fs::set_permissions(target, meta.permissions())?;
    } else if meta.is_file() {
        let mut input = File::open(source)?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(target)?;
        std::io::copy(&mut input, &mut output)?;
        output.set_permissions(meta.permissions())?;
    } else {
        bail!("Unsupported special file: {}", source.display());
    }
    Ok(())
}

pub enum MoveOutcome {
    Moved,
    CrossFilesystem,
}

pub fn move_entry(source: &Path, target: &Path) -> Result<MoveOutcome> {
    trace("MOVE source", source)?;
    trace("WRITE move target", target)?;
    let src = CString::new(source.as_os_str().as_bytes())?;
    let dst = CString::new(target.as_os_str().as_bytes())?;
    // Linux atomic no-replace rename: never overwrite even if a destination appears after validation.
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dst.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(MoveOutcome::Moved);
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EXDEV) {
        return Ok(MoveOutcome::CrossFilesystem);
    }
    Err(error).context("Atomic move failed")
}

pub fn rename_entry(source: &Path, target: &Path) -> Result<()> {
    match move_entry(source, target)? {
        MoveOutcome::Moved => Ok(()),
        MoveOutcome::CrossFilesystem => {
            bail!("Rename crosses filesystems; use Move to confirm a copy-then-remove operation")
        }
    }
}

pub fn crosses_filesystems(source: &Path, target: &Path) -> Result<bool> {
    let parent = target
        .parent()
        .context("Destination needs a parent directory")?;
    trace("READ move source metadata", source)?;
    trace("READ move destination directory metadata", parent)?;
    Ok(fs::symlink_metadata(source)?.dev() != fs::metadata(parent)?.dev())
}

pub fn copy_then_remove(source: &Path, target: &Path) -> Result<()> {
    trace("COPY-MOVE start", source)?;
    copy(source, target)
        .context("[VIMDIR-5] Cross-filesystem copy failed; source was not removed")?;
    sync_copied_entry(target)
        .context("[VIMDIR-5] Could not synchronize copied data; source was not removed")?;
    let parent = target
        .parent()
        .context("Destination needs a parent directory")?;
    trace("SYNC move destination directory", parent)?;
    File::open(parent)
        .and_then(|file| file.sync_all())
        .context(
            "[VIMDIR-5] Could not synchronize destination directory; source was not removed",
        )?;
    trace("COPY-MOVE copy complete", target)?;
    remove(source)
        .context("[VIMDIR-5] Copy completed but source cleanup failed; inspect both locations")?;
    trace("COPY-MOVE complete", target)?;
    Ok(())
}

fn sync_copied_entry(path: &Path) -> Result<()> {
    trace("SYNC copied entry", path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        return Ok(());
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            sync_copied_entry(&entry?.path())?;
        }
    }
    File::open(path)?.sync_all()?;
    Ok(())
}

pub fn trash(path: &Path) -> Result<()> {
    trace("TRASH via gio", path)?;
    let output = Command::new("gio")
        .arg("trash")
        .arg("--")
        .arg(path)
        .output()
        .context(
            "[VIMDIR-3] Could not run gio trash; install GIO or use explicit permanent deletion",
        )?;
    if !output.status.success() {
        bail!(
            "[VIMDIR-3] gio trash failed ({})\nPath: {}\n{}",
            output.status,
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    match path.symlink_metadata() {
        Ok(_) => bail!(
            "[VIMDIR-3] gio reported success but the source still exists: {}",
            path.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).context("[VIMDIR-3] Could not verify trashed source was removed");
        }
    }
    trace("TRASHED via gio", path)?;
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    trace("DELETE", path)?;
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn validate_target(source: &Path, target: &Path) -> Result<()> {
    if target.symlink_metadata().is_ok() {
        bail!("Destination already exists: {}", target.display());
    }
    let parent = target
        .parent()
        .context("Destination needs a parent directory")?
        .canonicalize()?;
    // Canonicalize the source's parent so a symlink entry itself remains a link, not its referent.
    let source_absolute = source
        .parent()
        .context("Source needs a parent")?
        .canonicalize()?
        .join(source.file_name().context("Invalid source")?);
    let target_absolute = parent.join(target.file_name().context("Invalid destination name")?);
    if target_absolute.starts_with(&source_absolute) {
        bail!("Cannot place an entry inside itself");
    }
    Ok(())
}

pub fn preview(path: &Path) -> Result<String> {
    const LIMIT_BYTES: u64 = 2 * 1024 * 1024;
    trace("READ viewer", path)?;
    if !fs::metadata(path)?.is_file() {
        bail!("Viewer supports regular files only");
    }
    // Nonblocking open prevents a regular-file → FIFO race from hanging the UI.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        bail!("Viewer supports regular files only");
    }
    let mut bytes = Vec::new();
    file.take(LIMIT_BYTES + 1).read_to_end(&mut bytes)?;
    let truncated = bytes.len() as u64 > LIMIT_BYTES;
    bytes.truncate(LIMIT_BYTES as usize);
    let mut text = String::from_utf8_lossy(&bytes).replace('\t', "    ");
    text.retain(|c| !c.is_control() || c == '\n');
    if truncated {
        text.push_str("\n[Preview limited to 2 MiB]");
    }
    Ok(text)
}

pub fn detail(entry: &Entry) -> Result<String> {
    trace("READ metadata", &entry.path)?;
    let meta = fs::symlink_metadata(&entry.path)?;
    Ok(format!(
        "{}\n\nSize: {} bytes\nMode: {:o}\nUID: {}  GID: {}\nSymlink: {}\nModified: {}",
        entry.path.display(),
        meta.len(),
        meta.mode() & 0o7777,
        meta.uid(),
        meta.gid(),
        entry.link,
        chrono::DateTime::<chrono::Local>::from(meta.modified()?).format("%F %T")
    ))
}
