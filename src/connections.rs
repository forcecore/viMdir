//! Recent successful SFTP targets and editing/completion for the connection prompt.
#[cfg(test)]
use crate::files;
use crate::logging::{self, Group};
use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const HISTORY_LIMIT: usize = 50;
const HISTORY_LIMIT_BYTES: u64 = 65_536;

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    connections: Vec<String>,
}

struct History {
    path: PathBuf,
    entries: Vec<String>,
}

pub struct Prompt {
    history: History,
    pub text: String,
    pub cursor: usize,
    pub error: String,
    recall: Option<usize>,
    draft: String,
    completion: Option<(Vec<String>, usize)>,
}

enum Direction {
    Older,
    Newer,
}

pub fn target(text: &str) -> Result<Vec<String>> {
    let words = shlex::split(text).context("Unclosed quote in SSH alias/directory")?;
    ensure!(
        !words.is_empty() && words.len() <= 2,
        "Enter SSH-alias [remote-directory]; quote paths containing spaces"
    );
    ensure!(
        !words[0].is_empty()
            && !words[0].starts_with('-')
            && !words[0].chars().any(char::is_whitespace)
            && !words[0].contains(['/', '\0']),
        "Enter an SSH host alias or user@host"
    );
    ensure!(
        words.iter().all(|word| !word.contains('\0')),
        "Connection target cannot contain NUL bytes"
    );
    Ok(words)
}

impl History {
    fn load() -> Result<Self> {
        let base = match std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(
                std::env::var_os("HOME").context("HOME is required for connection history")?,
            )
            .join(".local/state"),
        };
        ensure!(
            base.is_absolute(),
            "XDG_STATE_HOME must be an absolute directory: {}",
            base.display()
        );
        Self::read(base.join("vimdir/connections.yaml"))
    }

    fn read(path: PathBuf) -> Result<Self> {
        logging::trace(Group::Ssh, "READ recent SFTP connections", &path)?;
        let file = match fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self {
                    path,
                    entries: Vec::new(),
                });
            }
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("Read connection history {}", path.display()));
            }
        };
        let mut text = String::new();
        file.take(HISTORY_LIMIT_BYTES + 1)
            .read_to_string(&mut text)
            .with_context(|| format!("Read connection history {}", path.display()))?;
        ensure!(
            text.len() as u64 <= HISTORY_LIMIT_BYTES,
            "Connection history exceeds size limit: {}",
            path.display()
        );
        let saved: Saved = serde_saphyr::from_str(&text)
            .with_context(|| format!("Invalid connection history {}", path.display()))?;
        ensure!(
            saved.connections.len() <= HISTORY_LIMIT,
            "Too many saved connections in {}",
            path.display()
        );
        let mut entries = Vec::new();
        for text in saved.connections {
            let words = target(&text)
                .with_context(|| format!("Invalid connection in {}", path.display()))?;
            let canonical = shlex::try_join(words.iter().map(String::as_str))?;
            ensure!(
                !entries.contains(&canonical),
                "Duplicate connection in {}",
                path.display()
            );
            entries.push(canonical);
        }
        Ok(Self { path, entries })
    }

    fn remember(&mut self, text: &str) -> Result<()> {
        let words = target(text)?;
        let canonical = shlex::try_join(words.iter().map(String::as_str))?;
        // Reload so another instance's completed connections survive ordinary
        // sequential saves. Atomic publication keeps interrupted writes readable.
        let mut entries = Self::read(self.path.clone())?.entries;
        entries.retain(|entry| entry != &canonical);
        entries.insert(0, canonical);
        entries.truncate(HISTORY_LIMIT);
        let encoded = serde_saphyr::to_string(&Saved {
            connections: entries.clone(),
        })?;
        ensure!(
            encoded.len() as u64 <= HISTORY_LIMIT_BYTES,
            "Connection history exceeds size limit; target is too long"
        );
        let directory = self.path.parent().context("History directory missing")?;
        logging::trace(Group::Ssh, "WRITE connection history directory", directory)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)?;
        let temporary = directory.join(format!(
            ".connections-{}-{}.tmp",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::Ssh, "WRITE temporary connection history", &temporary)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| -> Result<()> {
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            drop(file);
            logging::trace(Group::Ssh, "WRITE recent SFTP connections", &self.path)?;
            fs::rename(&temporary, &self.path)?;
            Ok(())
        })();
        if let Err(error) = result {
            logging::trace(Group::Ssh, "REMOVE failed history write", &temporary)?;
            fs::remove_file(&temporary).with_context(|| {
                format!("{error:#}; also failed to remove {}", temporary.display())
            })?;
            return Err(error)
                .with_context(|| format!("Save connection history {}", self.path.display()));
        }
        self.entries = entries;
        Ok(())
    }
}

impl Prompt {
    pub fn load() -> Result<Self> {
        Ok(Self {
            history: History::load()?,
            text: String::new(),
            cursor: 0,
            error: String::new(),
            recall: None,
            draft: String::new(),
            completion: None,
        })
    }

    pub fn remember(&mut self) -> Result<()> {
        self.history.remember(&self.text)
    }

    pub fn suggestions(&self) -> Vec<&str> {
        if let Some((matches, _)) = &self.completion {
            return matches.iter().map(String::as_str).collect();
        }
        self.history
            .entries
            .iter()
            .filter(|entry| self.recall.is_some() || entry.starts_with(&self.text))
            .map(String::as_str)
            .collect()
    }

    fn replace(&mut self, text: String) {
        self.cursor = text.len();
        self.text = text;
    }

    fn recall(&mut self, direction: Direction) {
        self.completion = None;
        if self.history.entries.is_empty() {
            return;
        }
        match (self.recall, direction) {
            (None, Direction::Older) => {
                self.draft = self.text.clone();
                self.recall = Some(0);
            }
            (Some(index), Direction::Older) => {
                self.recall = Some((index + 1).min(self.history.entries.len() - 1))
            }
            (Some(0), Direction::Newer) => self.recall = None,
            (Some(index), Direction::Newer) => self.recall = Some(index - 1),
            (None, Direction::Newer) => return,
        }
        self.replace(
            self.recall
                .map(|index| self.history.entries[index].clone())
                .unwrap_or_else(|| self.draft.clone()),
        );
    }

    fn complete(&mut self, direction: Direction) {
        if self.completion.is_none() {
            let matches: Vec<_> = self
                .history
                .entries
                .iter()
                .filter(|entry| entry.starts_with(&self.text))
                .cloned()
                .collect();
            if matches.is_empty() {
                self.error = "No recent connection matches this prefix".into();
                return;
            }
            let index = match direction {
                Direction::Older => 0,
                Direction::Newer => matches.len() - 1,
            };
            self.completion = Some((matches, index));
        } else if let Some((matches, index)) = &mut self.completion {
            *index = match direction {
                Direction::Older => (*index + 1) % matches.len(),
                Direction::Newer => (*index + matches.len() - 1) % matches.len(),
            };
        }
        self.recall = None;
        let (matches, index) = self.completion.as_ref().unwrap();
        self.replace(matches[*index].clone());
    }

    pub fn edit(&mut self, key: KeyEvent) {
        self.error.clear();
        match key.code {
            KeyCode::Up => {
                if self.completion.is_some() {
                    self.complete(Direction::Newer);
                    return;
                }
                self.recall(Direction::Older);
                return;
            }
            KeyCode::Down => {
                if self.completion.is_some() {
                    self.complete(Direction::Older);
                    return;
                }
                self.recall(Direction::Newer);
                return;
            }
            KeyCode::Tab => {
                self.complete(Direction::Older);
                return;
            }
            KeyCode::BackTab => {
                self.complete(Direction::Newer);
                return;
            }
            _ => {}
        }
        self.recall = None;
        self.completion = None;
        let previous = || {
            self.text[..self.cursor]
                .char_indices()
                .next_back()
                .map(|(index, _)| index)
                .unwrap_or(0)
        };
        let next = || {
            self.text[self.cursor..]
                .chars()
                .next()
                .map(|ch| self.cursor + ch.len_utf8())
                .unwrap_or(self.cursor)
        };
        match key.code {
            KeyCode::Left => self.cursor = previous(),
            KeyCode::Right => self.cursor = next(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Backspace => {
                let index = previous();
                self.text.drain(index..self.cursor);
                self.cursor = index;
            }
            KeyCode::Delete => {
                let end = next();
                self.text.drain(self.cursor..end);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.text.clear();
                self.cursor = 0;
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.text.insert(self.cursor, ch);
                self.cursor += ch.len_utf8();
            }
            _ => {}
        }
    }

    pub fn history_path(&self) -> &Path {
        &self.history.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn recent_connections_persist_deduplicate_and_bound_history_without_losing_valid_data()
    -> Result<()> {
        let root = files::temp_dir()?.join(format!(
            "vd-connections-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let path = root.join("connections.yaml");
        eprintln!(
            "Writing/reading connection history fixture {}",
            path.display()
        );
        let result = (|| -> Result<()> {
            let mut history = History::read(path.clone())?;
            assert!(history.entries.is_empty());
            history.remember("storage '/space 한글'")?;
            history.remember("other /data")?;
            history.remember("storage \"/space 한글\"")?;
            let loaded = History::read(path.clone())?;
            assert_eq!(loaded.entries.len(), 2);
            assert_eq!(target(&loaded.entries[0])?, ["storage", "/space 한글"]);
            assert_eq!(loaded.entries[1], "other /data");
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
            // A stale in-memory instance must merge a later completed save.
            let mut stale = History::read(path.clone())?;
            history.remember("later /new")?;
            stale.remember("last /new")?;
            assert!(
                History::read(path.clone())?
                    .entries
                    .contains(&"later /new".into())
            );
            let before = fs::read(&path)?;
            assert!(history.remember("storage 'unclosed").is_err());
            assert_eq!(fs::read(&path)?, before);
            for index in 0..HISTORY_LIMIT + 3 {
                history.remember(&format!("host-{index} /data"))?;
            }
            let loaded = History::read(path.clone())?;
            assert_eq!(loaded.entries.len(), HISTORY_LIMIT);
            assert_eq!(
                loaded.entries[0],
                format!("host-{} /data", HISTORY_LIMIT + 2)
            );
            assert!(!loaded.entries.contains(&"host-0 /data".into()));
            assert!(
                fs::read_dir(&root)?.all(|entry| entry.unwrap().path() == path),
                "Atomic save leaked a scratch file"
            );
            for invalid in [
                "unknown: true\n",
                "connections: [\"bad 'quote\"]\n",
                "connections: [host, host]\n",
            ] {
                fs::write(&path, invalid)?;
                let error = History::read(path.clone())
                    .err()
                    .expect("Invalid history must fail");
                assert!(format!("{error:#}").contains(path.to_str().unwrap()));
                assert_eq!(fs::read_to_string(&path)?, invalid);
            }
            fs::write(&path, "x".repeat(HISTORY_LIMIT_BYTES as usize + 1))?;
            assert!(History::read(path.clone()).is_err());
            Ok(())
        })();
        eprintln!("Removing connection history fixture {}", root.display());
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    fn prompt_completes_prefixes_recalls_drafts_and_edits_unicode_safely() {
        let mut prompt = Prompt {
            history: History {
                path: PathBuf::from("unused"),
                entries: vec![
                    "storage /new".into(),
                    "storage /old".into(),
                    "other /data".into(),
                ],
            },
            text: "sto".into(),
            cursor: 3,
            error: String::new(),
            recall: None,
            draft: String::new(),
            completion: None,
        };
        let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
        prompt.edit(key(KeyCode::Tab));
        assert_eq!(prompt.text, "storage /new");
        assert_eq!(prompt.suggestions(), ["storage /new", "storage /old"]);
        prompt.edit(key(KeyCode::Tab));
        assert_eq!(prompt.text, "storage /old");
        prompt.edit(key(KeyCode::BackTab));
        assert_eq!(prompt.text, "storage /new");
        prompt.edit(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for ch in "draft".chars() {
            prompt.edit(key(KeyCode::Char(ch)));
        }
        prompt.edit(key(KeyCode::Up));
        prompt.edit(key(KeyCode::Up));
        assert_eq!(prompt.text, "storage /old");
        prompt.edit(key(KeyCode::Down));
        prompt.edit(key(KeyCode::Down));
        assert_eq!(prompt.text, "draft");
        prompt.edit(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        for ch in "가나.txt".chars() {
            prompt.edit(key(KeyCode::Char(ch)));
        }
        prompt.edit(key(KeyCode::Home));
        prompt.edit(key(KeyCode::Right));
        prompt.edit(key(KeyCode::Delete));
        assert_eq!(prompt.text, "가.txt");
        prompt.edit(key(KeyCode::Char('한')));
        assert_eq!(prompt.text, "가한.txt");
        prompt.edit(key(KeyCode::Backspace));
        assert_eq!(prompt.text, "가.txt");
        prompt.edit(key(KeyCode::End));
        assert_eq!(prompt.cursor, prompt.text.len());
        prompt.edit(key(KeyCode::Tab));
        assert!(!prompt.error.is_empty());
        assert_eq!(prompt.text, "가.txt");
        for invalid in [
            "",
            "-host",
            "host unquoted path",
            "host 'unterminated",
            "'two hosts'",
        ] {
            assert!(target(invalid).is_err());
        }
    }
}
