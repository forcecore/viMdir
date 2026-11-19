//! Session configuration, validated once at startup.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Default)]
pub struct Config {
    viewers: Vec<Association>,
    pub logging: crate::logging::Settings,
    pub path: Option<PathBuf>,
}

struct Association {
    suffix: String,
    command: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    logging: crate::logging::Settings,
    #[serde(default)]
    viewers: BTreeMap<String, ViewerRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ViewerRule {
    command: Vec<String>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|p| !p.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(
                std::env::var_os("HOME")
                    .context("HOME is required to locate ~/.config/vimdir/config.yaml")?,
            )
            .join(".config"),
        };
        ensure!(
            base.is_absolute(),
            "Configuration directory must be absolute: {}",
            base.display()
        );
        Self::read(&base.join("vimdir/config.yaml"))
    }

    fn read(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    path: Some(path.to_path_buf()),
                    ..Self::default()
                });
            }
            Err(err) => {
                return Err(err).with_context(|| format!("Read configuration {}", path.display()));
            }
        };
        let mut config = Self::parse(&text)
            .with_context(|| format!("Invalid configuration {}", path.display()))?;
        config.path = Some(path.to_path_buf());
        Ok(config)
    }

    fn parse(text: &str) -> Result<Self> {
        let raw: FileConfig = serde_saphyr::from_str(text)?;
        let mut associations = BTreeMap::new();
        for (extension, rule) in raw.viewers {
            let normalized = extension
                .strip_prefix('.')
                .unwrap_or(&extension)
                .to_lowercase();
            ensure!(
                !normalized.is_empty()
                    && normalized.split('.').all(|part| !part.is_empty())
                    && !normalized
                        .chars()
                        .any(|c| c.is_whitespace() || "/\\*?[]{}$".contains(c)),
                "viewers.{extension}: use a literal extension such as pdf or tar.gz"
            );
            ensure!(
                !associations.contains_key(&normalized),
                "Duplicate viewer extension after case normalization: {extension}"
            );
            ensure!(
                !rule.command.is_empty() && !rule.command[0].trim().is_empty(),
                "viewers.{extension}.command must name a program"
            );
            ensure!(
                !rule.command[0].contains('$'),
                "viewers.{extension}.command: program must be a literal executable, not a placeholder"
            );
            ensure!(
                rule.command.iter().skip(1).any(|arg| arg == "$path"),
                "viewers.{extension}.command must include $path as a separate argument"
            );
            ensure!(
                rule.command
                    .iter()
                    .all(|arg| !arg.contains("$path") || arg == "$path"),
                "viewers.{extension}.command: $path must be a separate argument"
            );
            ensure!(
                rule.command.iter().all(|arg| !arg.contains('\0')),
                "viewers.{extension}.command cannot contain NUL bytes"
            );
            associations.insert(normalized, rule.command);
        }
        let mut viewers: Vec<_> = associations
            .into_iter()
            .map(|(extension, command)| Association {
                suffix: format!(".{extension}"),
                command,
            })
            .collect();
        viewers.sort_by_key(|rule| std::cmp::Reverse(rule.suffix.len()));
        Ok(Self {
            viewers,
            logging: raw.logging,
            path: None,
        })
    }

    pub fn viewer_for(&self, path: &Path) -> Option<Command> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        let rule = self
            .viewers
            .iter()
            .find(|rule| name.len() > rule.suffix.len() && name.ends_with(&rule.suffix))?;
        let mut command = Command::new(&rule.command[0]);
        for argument in &rule.command[1..] {
            command.arg(if argument == "$path" {
                path.as_os_str()
            } else {
                OsStr::new(argument)
            });
        }
        Some(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files;

    #[test]
    fn logging_switches_are_optional_independent_and_strict() {
        for yaml in [
            "{}",
            "logging: {}",
            "logging: {ssh: true}",
            "logging: {errors: false, files: true, navigation: true}",
            "logging: {archives: true, viewers: true, bookmarks: true, app: true}",
        ] {
            assert!(Config::parse(yaml).is_ok(), "Valid config rejected: {yaml}");
        }
        for yaml in [
            "logging: {sshh: true}",
            "logging: {errors: 0}",
            "logging: {ssh: 'false'}",
            "logging: {files: null}",
            "logging: false",
            "verbosity_level: 1",
        ] {
            assert!(
                Config::parse(yaml).is_err(),
                "Invalid config accepted: {yaml}"
            );
        }
    }

    #[test]
    fn extension_matching_is_literal_case_insensitive_and_prefers_compound_suffixes() {
        let config = Config::parse(
            r#"
viewers:
  PDF:
    command: [pdf-viewer, --read-only, "$path"]
  .gz:
    command: [compressed-viewer, "$path"]
  tar.GZ:
    command: [archive-viewer, "$path", --list]
"#,
        )
        .unwrap();
        let path = Path::new("/tmp/file ' $(touch PWNED).pDf");
        let command = config.viewer_for(path).unwrap();
        assert_eq!(command.get_program(), "pdf-viewer");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [OsStr::new("--read-only"), path.as_os_str()]
        );
        assert_eq!(
            config
                .viewer_for(Path::new("/tmp/bundle.TAR.gz"))
                .unwrap()
                .get_program(),
            "archive-viewer"
        );
        assert_eq!(
            config
                .viewer_for(Path::new("/tmp/file.gz"))
                .unwrap()
                .get_program(),
            "compressed-viewer"
        );
        for name in [
            "/tmp/file.pdf.bak",
            "/tmp/no_extension",
            "/tmp/.pdf",
            "/tmp/filepng",
        ] {
            assert!(
                config.viewer_for(Path::new(name)).is_none(),
                "Unexpected extension match: {name}"
            );
        }
        assert!(
            Config::parse("viewers: {}\n")
                .unwrap()
                .viewer_for(path)
                .is_none()
        );
    }

    #[test]
    fn invalid_viewer_configuration_is_rejected_instead_of_ignored() {
        for yaml in [
            "unknown: true\n",
            "viewers: {pdf: {command: [viewer, '$path'], typo: true}}",
            "viewers: {pdf: {}}",
            "viewers: {pdf: {command: []}}",
            "viewers: {pdf: {command: ['', '$path']}}",
            "viewers: {pdf: {command: [viewer, --no-path]}}",
            "viewers: {pdf: {command: ['$path', '$path']}}",
            "viewers: {pdf: {command: [viewer, '$path', '--file=$path']}}",
            "viewers: {pdf: {command: viewer}}",
            "viewers: {'': {command: [viewer, '$path']}}",
            "viewers: {'*.pdf': {command: [viewer, '$path']}}",
            "viewers: {'tar..gz': {command: [viewer, '$path']}}",
            "viewers: {PDF: {command: [one, '$path']}, .pdf: {command: [two, '$path']}}",
            "viewers: {pdf: {command: [one, '$path']}, pdf: {command: [two, '$path']}}",
            "viewers: [broken",
        ] {
            assert!(
                Config::parse(yaml).is_err(),
                "Invalid config was accepted: {yaml}"
            );
        }
    }

    #[test]
    fn missing_config_is_optional_but_an_invalid_existing_file_names_its_path() {
        let directory = files::temp_dir().unwrap().join(format!(
            "vd-config-unit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("config.yaml");
        eprintln!("Reading absent configuration {}", path.display());
        assert!(
            Config::read(&path)
                .unwrap()
                .viewer_for(Path::new("/tmp/file.pdf"))
                .is_none()
        );
        eprintln!("Writing invalid configuration {}", path.display());
        fs::create_dir(&directory).unwrap();
        fs::write(&path, "viewers: {pdf: {command: []}}").unwrap();
        let error = Config::read(&path).err().expect("Invalid config must fail");
        eprintln!("Removing configuration fixture {}", directory.display());
        fs::remove_dir_all(&directory).unwrap();
        assert!(error.to_string().contains(path.to_str().unwrap()));
        assert!(format!("{error:#}").contains("viewers.pdf.command"));
    }
}
