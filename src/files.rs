use crate::logging::{self, Group};
use anyhow::{Context, Result, bail};
use std::{
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt, symlink},
    },
    path::{Component, Path, PathBuf},
    process::Command,
    time::SystemTime,
};

pub fn temp_dir() -> Result<PathBuf> {
    private_temp_dir(&std::env::temp_dir(), unsafe { libc::getuid() })
}

fn private_temp_dir(base: &Path, uid: u32) -> Result<PathBuf> {
    if !base.is_absolute() {
        bail!(
            "Temporary base directory must be absolute: {}",
            base.display()
        );
    }
    let directory = base.join(format!("vimdir-{uid}"));
    logging::trace(Group::App, "WRITE private temporary directory", &directory)?;
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Create temporary directory {}", directory.display()));
        }
    }
    logging::trace(
        Group::App,
        "READ private temporary directory metadata",
        &directory,
    )?;
    let metadata = fs::symlink_metadata(&directory)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o777 != 0o700
    {
        bail!(
            "Temporary directory {} must be a real directory owned by UID {uid} with mode 0700",
            directory.display()
        );
    }
    Ok(directory)
}

#[cfg(test)]
mod temporary_directory_tests {
    use super::*;

    #[test]
    fn private_temporary_directory_rejects_symlinks_permissions_and_wrong_owner() -> Result<()> {
        let uid = unsafe { libc::getuid() };
        let fixture = temp_dir()?.join(format!(
            "temp-root-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)?
                .as_nanos()
        ));
        eprintln!("Writing temporary-directory fixtures {}", fixture.display());
        fs::create_dir(&fixture)?;
        let result = (|| -> Result<()> {
            let directory = private_temp_dir(&fixture, uid)?;
            assert_eq!(directory, fixture.join(format!("vimdir-{uid}")));
            assert_eq!(private_temp_dir(&fixture, uid)?, directory);
            let metadata = fs::symlink_metadata(&directory)?;
            assert_eq!(metadata.uid(), uid);
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o755))?;
            assert!(private_temp_dir(&fixture, uid).is_err());
            fs::remove_dir(&directory)?;
            let target = fixture.join("untouched");
            fs::create_dir(&target)?;
            fs::write(target.join("keep"), b"negative control")?;
            symlink(&target, &directory)?;
            assert!(private_temp_dir(&fixture, uid).is_err());
            fs::remove_file(&directory)?;
            fs::write(&directory, b"regular file")?;
            assert!(private_temp_dir(&fixture, uid).is_err());
            assert!(private_temp_dir(&fixture, uid + 1).is_err());
            assert!(private_temp_dir(Path::new("relative"), uid).is_err());
            eprintln!(
                "Reading temporary-directory negative control {}",
                target.join("keep").display()
            );
            assert_eq!(fs::read(target.join("keep"))?, b"negative control");
            Ok(())
        })();
        eprintln!(
            "Removing temporary-directory fixtures {}",
            fixture.display()
        );
        fs::remove_dir_all(fixture)?;
        result
    }
}

#[derive(Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub folded_name: String,
    pub directory: bool,
    pub link: bool,
    pub dangling_link: bool,
    pub executable: bool,
    pub size_bytes: u64,
    pub modified: SystemTime,
    pub parent: bool,
}

impl Entry {
    pub fn from_find_path(
        path: PathBuf,
        metadata: &fs::Metadata,
        modified: SystemTime,
    ) -> Result<Self> {
        let name = path
            .file_name()
            .context("Find path has no filename")?
            .to_string_lossy()
            .into_owned();
        let link = metadata.is_symlink();
        Ok(Self {
            folded_name: name.to_lowercase(),
            name,
            directory: metadata.is_dir(),
            link,
            dangling_link: link && matches!(symlink_target(&path)?, SymlinkTarget::Dangling),
            executable: metadata.permissions().mode() & 0o111 != 0,
            size_bytes: metadata.len(),
            modified,
            path,
            parent: false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sort {
    Name,
    Extension,
    Size,
    Modified,
}

pub(crate) fn sort_listing_entries(entries: &mut [Entry], sort: Sort, reverse: bool) {
    entries.sort_by(|a, b| {
        (b.directory || b.link)
            .cmp(&(a.directory || a.link))
            .then_with(|| {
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
    logging::trace(Group::Navigation, "READ shell PWD", &pwd)?;
    if pwd.is_absolute() {
        let logical = logical_path(&pwd)?;
        if fs::canonicalize(&logical).is_ok_and(|p| p == physical) {
            return Ok(logical);
        }
    }
    logging::trace(Group::Navigation, "IGNORE stale shell PWD", &pwd)?;
    Ok(physical)
}

pub(crate) enum SymlinkTarget {
    Directory,
    Dangling,
    Other,
}

pub(crate) fn symlink_target(path: &Path) -> Result<SymlinkTarget> {
    logging::trace(Group::Navigation, "READ symlink target", path)?;
    match fs::metadata(path) {
        Ok(target) if target.is_dir() => Ok(SymlinkTarget::Directory),
        Ok(_) => Ok(SymlinkTarget::Other),
        Err(error)
            if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                || error.raw_os_error() == Some(libc::ELOOP) =>
        {
            Ok(SymlinkTarget::Dangling)
        }
        Err(error) => {
            // Preserve the existing non-navigable entry when its target cannot be read.
            logging::trace(
                Group::Navigation,
                &format!("READ symlink target failed: {error}"),
                path,
            )?;
            Ok(SymlinkTarget::Other)
        }
    }
}

pub fn list(
    path: &Path,
    hidden: bool,
    sort: Sort,
    reverse: bool,
    query: &str,
    cancelled: impl Fn() -> bool,
) -> Result<Listing> {
    logging::trace(Group::Navigation, "READ directory", path)?;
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
        let entry_path = item.path();
        let meta = fs::symlink_metadata(&entry_path)?;
        let link = meta.is_symlink();
        let target = link.then(|| symlink_target(&entry_path)).transpose()?;
        entries.push(Entry {
            path: entry_path,
            folded_name: name.to_lowercase(),
            name,
            directory: meta.is_dir() || matches!(target, Some(SymlinkTarget::Directory)),
            link,
            dangling_link: matches!(target, Some(SymlinkTarget::Dangling)),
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
    sort_listing_entries(&mut entries, sort, reverse);
    if let Some(parent) = path.parent() {
        entries.insert(
            0,
            Entry {
                path: parent.to_path_buf(),
                name: "..".into(),
                folded_name: "..".into(),
                directory: true,
                link: false,
                dangling_link: false,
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
    logging::trace(Group::Files, "READ copy source", source)?;
    logging::trace(Group::Files, "WRITE copy target", target)?;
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

pub fn move_entry(source: &Path, target: &Path, group: Group) -> Result<MoveOutcome> {
    logging::trace(group, "MOVE source", source)?;
    logging::trace(group, "WRITE move target", target)?;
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

pub fn rename_entry(source: &Path, target: &Path, group: Group) -> Result<()> {
    match move_entry(source, target, group)? {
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
    logging::trace(Group::Files, "READ move source metadata", source)?;
    logging::trace(
        Group::Files,
        "READ move destination directory metadata",
        parent,
    )?;
    Ok(fs::symlink_metadata(source)?.dev() != fs::metadata(parent)?.dev())
}

pub fn copy_then_remove(source: &Path, target: &Path) -> Result<()> {
    logging::trace(Group::Files, "COPY-MOVE start", source)?;
    copy(source, target)
        .context("[VIMDIR-5] Cross-filesystem copy failed; source was not removed")?;
    sync_copied_entry(target)
        .context("[VIMDIR-5] Could not synchronize copied data; source was not removed")?;
    let parent = target
        .parent()
        .context("Destination needs a parent directory")?;
    logging::trace(Group::Files, "SYNC move destination directory", parent)?;
    File::open(parent)
        .and_then(|file| file.sync_all())
        .context(
            "[VIMDIR-5] Could not synchronize destination directory; source was not removed",
        )?;
    logging::trace(Group::Files, "COPY-MOVE copy complete", target)?;
    remove(source)
        .context("[VIMDIR-5] Copy completed but source cleanup failed; inspect both locations")?;
    logging::trace(Group::Files, "COPY-MOVE complete", target)?;
    Ok(())
}

fn sync_copied_entry(path: &Path) -> Result<()> {
    logging::trace(Group::Files, "SYNC copied entry", path)?;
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
    logging::trace(Group::Files, "TRASH via gio", path)?;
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
    logging::trace(Group::Files, "TRASHED via gio", path)?;
    Ok(())
}

pub fn remove(path: &Path) -> Result<()> {
    logging::trace(Group::Files, "DELETE", path)?;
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

pub fn detail(entry: &Entry) -> Result<String> {
    logging::trace(Group::Files, "READ metadata", &entry.path)?;
    let meta = fs::symlink_metadata(&entry.path)?;
    crate::file_info::local(
        format!(
            "{}\n\nSize: {} bytes\nMode: {:o}\nUID: {}  GID: {}\nSymlink: {}\nModified: {}",
            entry.path.display(),
            meta.len(),
            meta.mode() & 0o7777,
            meta.uid(),
            meta.gid(),
            entry.link,
            chrono::DateTime::<chrono::Local>::from(meta.modified()?).format("%F %T")
        ),
        &entry.path,
    )
}
