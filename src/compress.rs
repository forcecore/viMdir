//! Compression dialog state and safe publication of archives created by Ark.
use crate::files;
use crate::logging::{self, Group};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const FORMATS: [&str; 4] = [".tar.zst", ".zip", ".tar.gz", ".7z"];

#[derive(Clone, Copy, PartialEq)]
pub enum Focus {
    Format,
    Name,
    Ok,
    Cancel,
}

pub struct Compression {
    pub directory: PathBuf,
    pub targets: Vec<PathBuf>,
    pub name: String,
    pub format: usize,
    pub focus: Focus,
    pub error: String,
}

pub struct WorkArchive {
    directory: PathBuf,
    pub path: PathBuf,
}

impl Focus {
    pub fn next(self) -> Self {
        match self {
            Self::Format => Self::Name,
            Self::Name => Self::Ok,
            Self::Ok => Self::Cancel,
            Self::Cancel => Self::Format,
        }
    }
    pub fn previous(self) -> Self {
        match self {
            Self::Format => Self::Cancel,
            Self::Name => Self::Format,
            Self::Ok => Self::Name,
            Self::Cancel => Self::Ok,
        }
    }
}

impl Compression {
    pub fn new(directory: PathBuf, targets: Vec<PathBuf>) -> Result<Self> {
        ensure!(!targets.is_empty(), "Select files or folders to compress");
        let source = if targets.len() == 1 {
            &targets[0]
        } else {
            &directory
        };
        let name = source
            .file_stem()
            .filter(|stem| !stem.is_empty())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".into());
        Ok(Self {
            directory,
            targets,
            name,
            format: 0,
            focus: Focus::Format,
            error: String::new(),
        })
    }

    pub fn destination(&self) -> PathBuf {
        self.directory
            .join(format!("{}{}", self.name, FORMATS[self.format]))
    }

    pub fn validate_destination(&self) -> Result<PathBuf> {
        ensure!(
            !self.name.is_empty()
                && self.name != "."
                && self.name != ".."
                && !self.name.contains('/')
                && !self.name.chars().any(char::is_control),
            "Enter an archive name without directory separators or control characters"
        );
        let destination = self.destination();
        logging::trace(
            Group::Archives,
            "READ compression destination",
            &destination,
        )?;
        match fs::symlink_metadata(&destination) {
            Ok(_) => bail!("Destination already exists: {}", destination.display()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(destination),
            Err(error) => Err(error)
                .with_context(|| format!("Check archive destination {}", destination.display())),
        }
    }
}

impl WorkArchive {
    pub fn new(destination: &Path) -> Result<Self> {
        let parent = destination
            .parent()
            .context("Archive needs a destination folder")?;
        let directory = parent.join(format!(
            ".vimdir-compress-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(
            Group::Archives,
            "WRITE compression working folder",
            &directory,
        )?;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .with_context(|| {
                format!("Create compression working folder {}", directory.display())
            })?;
        let path = directory.join(
            destination
                .file_name()
                .context("Archive needs a filename")?,
        );
        Ok(Self { directory, path })
    }

    pub fn publish(&self, destination: &Path) -> Result<()> {
        logging::trace(Group::Archives, "READ completed archive", &self.path)?;
        let metadata = fs::symlink_metadata(&self.path)
            .with_context(|| format!("Ark did not create {}", self.path.display()))?;
        ensure!(
            metadata.is_file() && metadata.len() > 0,
            "Ark did not produce a nonempty regular archive file"
        );
        logging::trace(Group::Archives, "SYNC completed archive", &self.path)?;
        fs::File::open(&self.path)?.sync_all()?;
        // The working folder is on the destination filesystem. Atomic no-replace
        // rename also protects a destination created while Ark was running.
        files::rename_entry(&self.path, destination, Group::Archives)
    }

    pub fn remove(&self) -> Result<()> {
        logging::trace(
            Group::Archives,
            "REMOVE compression working folder",
            &self.directory,
        )?;
        fs::remove_dir_all(&self.directory).with_context(|| {
            format!(
                "Remove compression working folder {}",
                self.directory.display()
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_use_one_input_stem_or_the_current_directory_stem() {
        for (directory, targets, expected) in [
            (
                "/tmp/project.release",
                vec!["/tmp/project.release/source.tar.gz"],
                "source.tar",
            ),
            (
                "/tmp/project.release",
                vec!["/tmp/project.release/folder.name"],
                "folder",
            ),
            (
                "/tmp/project.release",
                vec!["/tmp/project.release/.hidden"],
                ".hidden",
            ),
            (
                "/tmp/project.release",
                vec!["/tmp/project.release/a", "/tmp/project.release/b"],
                "project",
            ),
            ("/", vec!["/a", "/b"], "archive"),
        ] {
            let dialog = Compression::new(
                directory.into(),
                targets.into_iter().map(PathBuf::from).collect(),
            )
            .unwrap();
            assert_eq!(dialog.name, expected);
            assert_eq!(
                dialog.destination(),
                Path::new(directory).join(format!("{expected}.tar.zst"))
            );
        }
        assert!(Compression::new("/tmp".into(), Vec::new()).is_err());
    }

    #[test]
    fn publication_never_replaces_a_destination_created_while_compressing() -> Result<()> {
        let directory = files::temp_dir()?.join(format!(
            "vd-publish-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&directory)?;
        let result = (|| -> Result<()> {
            let destination = directory.join("result.zip");
            let work = WorkArchive::new(&destination)?;
            eprintln!(
                "Writing staged output {} and competing destination {}",
                work.path.display(),
                destination.display()
            );
            fs::write(&work.path, b"new archive")?;
            fs::write(&destination, b"existing archive")?;
            assert!(work.publish(&destination).is_err());
            eprintln!("Reading preserved destination {}", destination.display());
            assert_eq!(fs::read(&destination)?, b"existing archive");
            fs::remove_file(&destination)?;
            work.publish(&destination)?;
            work.remove()?;
            eprintln!(
                "Reading newly published destination {}",
                destination.display()
            );
            assert_eq!(fs::read(&destination)?, b"new archive");
            Ok(())
        })();
        eprintln!("Removing publication fixture {}", directory.display());
        fs::remove_dir_all(directory)?;
        result
    }
}
