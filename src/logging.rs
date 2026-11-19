//! Session logging, filtered by feature and created only on the first enabled event.
use crate::files;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    #[serde(deserialize_with = "boolean")]
    pub errors: bool,
    #[serde(deserialize_with = "boolean")]
    pub ssh: bool,
    #[serde(deserialize_with = "boolean")]
    pub files: bool,
    #[serde(deserialize_with = "boolean")]
    pub navigation: bool,
    #[serde(deserialize_with = "boolean")]
    pub archives: bool,
    #[serde(deserialize_with = "boolean")]
    pub viewers: bool,
    #[serde(deserialize_with = "boolean")]
    pub bookmarks: bool,
    #[serde(deserialize_with = "boolean")]
    pub app: bool,
}

// deserialize_bool permits string coercion in serde-saphyr. Inspect the actual
// scalar type so quoted booleans, numbers, and null cannot silently change policy.
fn boolean<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<bool, D::Error> {
    struct Boolean;
    impl serde::de::Visitor<'_> for Boolean {
        type Value = bool;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a YAML boolean (true or false)")
        }
        fn visit_bool<E: serde::de::Error>(self, value: bool) -> std::result::Result<bool, E> {
            Ok(value)
        }
    }
    deserializer.deserialize_any(Boolean)
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            errors: true,
            ssh: false,
            files: false,
            navigation: false,
            archives: false,
            viewers: false,
            bookmarks: false,
            app: false,
        }
    }
}

#[derive(Clone, Copy)]
pub enum Group {
    Ssh,
    Files,
    Navigation,
    Archives,
    Viewers,
    Bookmarks,
    App,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Files => "files",
            Self::Navigation => "navigation",
            Self::Archives => "archives",
            Self::Viewers => "viewers",
            Self::Bookmarks => "bookmarks",
            Self::App => "app",
        }
    }

    fn enabled(self, settings: &Settings) -> bool {
        match self {
            Self::Ssh => settings.ssh,
            Self::Files => settings.files,
            Self::Navigation => settings.navigation,
            Self::Archives => settings.archives,
            Self::Viewers => settings.viewers,
            Self::Bookmarks => settings.bookmarks,
            Self::App => settings.app,
        }
    }
}

struct SessionLog {
    settings: Settings,
    directory: PathBuf,
    output: Mutex<Option<(PathBuf, File)>>,
}

impl SessionLog {
    fn write(&self, group: Group, severity: &str, action: &str, path: &Path) -> Result<()> {
        let mut output = self.output.lock().unwrap();
        if output.is_none() {
            let log_path = self.directory.join(format!(
                "vimdir-{}-{}-{}.log",
                unsafe { libc::getuid() },
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ));
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&log_path)
                .with_context(|| format!("Create session log {}", log_path.display()))?;
            writeln!(
                file,
                "{} INFO app WRITE log {log_path:?}",
                chrono::Local::now().format("%F %T")
            )?;
            *output = Some((log_path, file));
        }
        let (log_path, file) = output.as_mut().unwrap();
        writeln!(
            file,
            "{} {severity} {} {action} {path:?}",
            chrono::Local::now().format("%F %T"),
            group.name()
        )
        .with_context(|| format!("Write session log {}", log_path.display()))
    }

    fn trace(&self, group: Group, action: &str, path: &Path) -> Result<()> {
        if !group.enabled(&self.settings) {
            return Ok(());
        }
        self.write(group, "TRACE", action, path)
    }

    fn error(&self, group: Group, action: &str, path: &Path) -> Result<()> {
        if !self.settings.errors {
            return Ok(());
        }
        self.write(group, "ERROR", action, path)
    }

    fn path(&self) -> Option<PathBuf> {
        self.output
            .lock()
            .unwrap()
            .as_ref()
            .map(|(path, _)| path.clone())
    }
}

static LOG: OnceLock<SessionLog> = OnceLock::new();

pub fn init(settings: Settings) -> Result<()> {
    // Validate before installing the logger: temp_dir itself emits app diagnostics.
    let directory = files::temp_dir()?;
    ensure!(
        LOG.set(SessionLog {
            settings,
            directory,
            output: Mutex::new(None)
        })
        .is_ok(),
        "Session logging was already initialized"
    );
    Ok(())
}

pub fn trace(group: Group, action: &str, path: &Path) -> Result<()> {
    match LOG.get() {
        Some(log) => log.trace(group, action, path),
        None => Ok(()), // Startup/config validation precedes logging initialization.
    }
}

pub fn error(group: Group, action: &str, path: &Path) -> Result<()> {
    match LOG.get() {
        Some(log) => log.error(group, action, path),
        None => Ok(()), // Invalid startup configuration is reported on stderr.
    }
}

pub fn path() -> Option<PathBuf> {
    LOG.get().and_then(SessionLog::path)
}

pub fn error_notice() -> String {
    let disabled = LOG.get().is_some_and(|log| !log.settings.errors);
    match (disabled, path()) {
        (true, Some(path)) => format!("Error logging disabled. Diagnostic log: {}", path.display()),
        (true, None) => "Error logging disabled (logging.errors: false).".into(),
        (false, Some(path)) => format!("Log: {}", path.display()),
        (false, None) => "No log file has been created.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn defaults_disable_all_diagnostics_and_enable_only_errors() {
        let settings = Settings::default();
        assert!(settings.errors);
        for group in [
            Group::Ssh,
            Group::Files,
            Group::Navigation,
            Group::Archives,
            Group::Viewers,
            Group::Bookmarks,
            Group::App,
        ] {
            assert!(
                !group.enabled(&settings),
                "{} enabled by default",
                group.name()
            );
        }
    }

    #[test]
    fn filtering_is_lazy_and_errors_are_independent_of_feature_switches() -> Result<()> {
        let root = files::temp_dir()?.join(format!(
            "logging-unit-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        eprintln!("Writing logging fixtures {}", root.display());
        std::fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            for (index, settings) in [
                Settings::default(),
                Settings {
                    errors: false,
                    ssh: true,
                    ..Settings::default()
                },
                Settings {
                    errors: false,
                    ..Settings::default()
                },
            ]
            .into_iter()
            .enumerate()
            {
                let directory = root.join(index.to_string());
                eprintln!("Writing log fixture directory {}", directory.display());
                fs::create_dir(&directory)?;
                let log = SessionLog {
                    settings,
                    directory: directory.clone(),
                    output: Mutex::new(None),
                };
                log.trace(Group::Files, "DISABLED_FILE_TRACE", Path::new("/file"))?;
                assert!(log.path().is_none());
                log.trace(Group::Ssh, "SSH_TRACE", Path::new("/remote"))?;
                assert_eq!(log.path().is_some(), settings.ssh);
                log.error(Group::Ssh, "SSH_FAILURE", Path::new("/remote"))?;
                log.error(Group::Files, "FILE_FAILURE", Path::new("/file"))?;
                if let Some(path) = log.path() {
                    eprintln!("Reading log fixture {}", path.display());
                    let text = fs::read_to_string(&path)?;
                    assert!(!text.contains("DISABLED_FILE_TRACE"));
                    assert_eq!(text.contains("TRACE ssh SSH_TRACE"), settings.ssh);
                    assert_eq!(text.contains("ERROR ssh SSH_FAILURE"), settings.errors);
                    assert_eq!(text.contains("ERROR files FILE_FAILURE"), settings.errors);
                    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
                } else {
                    assert_eq!(fs::read_dir(directory)?.count(), 0);
                }
            }
            Ok(())
        })();
        eprintln!("Removing logging fixtures {}", root.display());
        fs::remove_dir_all(root)?;
        result
    }
}
