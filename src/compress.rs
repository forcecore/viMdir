//! Compression dialog state and destination validation.
use crate::logging::{self, Group};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub const GZIP: &str = ".gz";
pub const FORMATS: [&str; 5] = [".tar.zst", ".zip", ".tar.gz", ".7z", GZIP];
pub const GZIP_INPUT_ERROR: &str = ".gz needs one file. Use .tar.gz for multiple files or folders.";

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

    pub fn validate_name(&self) -> Result<PathBuf> {
        ensure!(
            FORMATS[self.format] != GZIP || self.targets.len() == 1,
            "{GZIP_INPUT_ERROR}"
        );
        ensure!(
            !self.name.is_empty()
                && self.name != "."
                && self.name != ".."
                && !self.name.contains('/')
                && !self.name.chars().any(char::is_control),
            "Enter an archive name without directory separators or control characters"
        );
        Ok(self.destination())
    }
}

pub fn require_absent(destination: &Path) -> Result<()> {
    logging::trace(Group::Archives, "READ archive destination", destination)?;
    match fs::symlink_metadata(destination) {
        Ok(_) => bail!("Destination already exists: {}", destination.display()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("Check archive destination {}", destination.display())),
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
}
