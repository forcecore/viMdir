//! Persistent directory marks, separated by local browsing and SSH user/host.
#[cfg(test)]
use crate::files;
use crate::logging::{self, Group};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: u64 = 1_048_576;
type Marks = BTreeMap<char, PathBuf>;

#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    Local,
    Ssh { user: String, host: String },
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    local: Marks,
    ssh: BTreeMap<String, BTreeMap<String, Marks>>,
}

pub struct Store {
    path: PathBuf,
    scope: Scope,
    pub marks: Marks,
}

#[derive(Clone, Copy)]
pub enum Purpose {
    Save,
    Jump,
}

pub struct Dialog {
    pub store: Store,
    pub purpose: Purpose,
    pub cursor: usize,
    pub error: String,
}

impl Scope {
    pub fn from_ssh_config(config: &str) -> Result<Self> {
        let user = config
            .lines()
            .find_map(|line| line.strip_prefix("user "))
            .filter(|value| !value.is_empty())
            .context("OpenSSH did not resolve a username")?;
        let host = config
            .lines()
            .find_map(|line| line.strip_prefix("hostname "))
            .filter(|value| !value.is_empty())
            .context("OpenSSH did not resolve a hostname")?;
        Ok(Self::Ssh {
            user: user.into(),
            host: host.to_ascii_lowercase(),
        })
    }

    pub fn label(&self) -> String {
        match self {
            Self::Local => "Local".into(),
            Self::Ssh { user, host } => format!("{user}@{host}"),
        }
    }
}

impl Saved {
    fn read(path: &Path) -> Result<Self> {
        logging::trace(Group::Bookmarks, "READ directory bookmarks", path)?;
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(error).with_context(|| format!("Read bookmarks {}", path.display()));
            }
        };
        let mut text = String::new();
        file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
        ensure!(
            text.len() as u64 <= MAX_BYTES,
            "Bookmarks exceed size limit: {}",
            path.display()
        );
        let saved: Self = serde_saphyr::from_str(&text)
            .with_context(|| format!("Invalid bookmarks {}", path.display()))?;
        for marks in
            std::iter::once(&saved.local).chain(saved.ssh.values().flat_map(BTreeMap::values))
        {
            for (letter, directory) in marks {
                ensure!(
                    letter.is_ascii_lowercase(),
                    "Invalid bookmark letter {letter:?} in {}",
                    path.display()
                );
                ensure!(
                    directory.is_absolute()
                        && !directory.as_os_str().as_encoded_bytes().contains(&0),
                    "Invalid bookmark path {} in {}",
                    directory.display(),
                    path.display()
                );
            }
        }
        for (host, users) in &saved.ssh {
            ensure!(
                !host.is_empty(),
                "Empty SSH bookmark host in {}",
                path.display()
            );
            ensure!(
                users.keys().all(|user| !user.is_empty()),
                "Empty SSH bookmark user in {}",
                path.display()
            );
        }
        Ok(saved)
    }

    fn marks(&self, scope: &Scope) -> Option<&Marks> {
        match scope {
            Scope::Local => Some(&self.local),
            Scope::Ssh { user, host } => self.ssh.get(host)?.get(user),
        }
    }

    fn marks_mut(&mut self, scope: &Scope) -> &mut Marks {
        match scope {
            Scope::Local => &mut self.local,
            Scope::Ssh { user, host } => self
                .ssh
                .entry(host.clone())
                .or_default()
                .entry(user.clone())
                .or_default(),
        }
    }
}

impl Store {
    pub fn load(scope: Scope) -> Result<Self> {
        let base = match std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => {
                PathBuf::from(std::env::var_os("HOME").context("HOME is required for bookmarks")?)
                    .join(".local/state")
            }
        };
        ensure!(
            base.is_absolute(),
            "XDG_STATE_HOME must be an absolute directory: {}",
            base.display()
        );
        Self::read(base.join("vimdir/bookmarks.yaml"), scope)
    }

    fn read(path: PathBuf, scope: Scope) -> Result<Self> {
        let saved = Saved::read(&path)?;
        let marks = saved.marks(&scope).cloned().unwrap_or_default();
        Ok(Self { path, scope, marks })
    }

    pub fn scope_label(&self) -> String {
        self.scope.label()
    }

    pub fn save(&mut self, letter: char, directory: &Path) -> Result<()> {
        ensure!(
            letter.is_ascii_lowercase(),
            "Bookmark letters must be a to z"
        );
        ensure!(
            directory.is_absolute(),
            "Bookmark directory must be absolute: {}",
            directory.display()
        );
        ensure!(
            directory.to_str().is_some(),
            "Bookmark directory is not valid UTF-8: {}",
            directory.display()
        );
        ensure!(
            !directory.as_os_str().as_encoded_bytes().contains(&0),
            "Bookmark directory contains NUL"
        );
        self.update(|marks| {
            marks.insert(letter, directory.to_path_buf());
            Ok(())
        })
    }

    pub fn remove(&mut self, letter: char) -> Result<()> {
        ensure!(
            letter.is_ascii_lowercase(),
            "Bookmark letters must be a to z"
        );
        self.update(|marks| {
            ensure!(
                marks.remove(&letter).is_some(),
                "Bookmark {letter} is not set"
            );
            Ok(())
        })
    }

    fn update(&mut self, change: impl FnOnce(&mut Marks) -> Result<()>) -> Result<()> {
        let parent = self
            .path
            .parent()
            .context("Bookmark storage directory missing")?;
        logging::trace(Group::Bookmarks, "WRITE bookmark storage directory", parent)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let lock_path = parent.join("bookmarks.lock");
        logging::trace(Group::Bookmarks, "WRITE bookmark lock", &lock_path)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)?;
        // The File owns the process lock and releases it on every return path.
        // Only the dependent read, merge, and atomic write are protected.
        lock.lock()?;
        let mut saved = Saved::read(&self.path)?;
        change(saved.marks_mut(&self.scope))?;
        let encoded = serde_saphyr::to_string(&saved)?;
        ensure!(
            encoded.len() as u64 <= MAX_BYTES,
            "Bookmarks exceed size limit: {}",
            self.path.display()
        );
        let temporary = parent.join(format!(
            ".bookmarks-{}-{}.tmp",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        logging::trace(Group::Bookmarks, "WRITE temporary bookmarks", &temporary)?;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| -> Result<()> {
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            drop(file);
            logging::trace(Group::Bookmarks, "WRITE directory bookmarks", &self.path)?;
            fs::rename(&temporary, &self.path)?;
            Ok(())
        })();
        if let Err(error) = result {
            logging::trace(Group::Bookmarks, "REMOVE failed bookmark write", &temporary)?;
            fs::remove_file(&temporary).with_context(|| {
                format!("{error:#}; also failed to remove {}", temporary.display())
            })?;
            return Err(error).with_context(|| format!("Save bookmarks {}", self.path.display()));
        }
        drop(lock);
        self.marks = saved.marks(&self.scope).cloned().unwrap_or_default();
        Ok(())
    }
}

impl Dialog {
    pub fn open(scope: Scope, purpose: Purpose) -> Result<Self> {
        Ok(Self {
            store: Store::load(scope)?,
            purpose,
            cursor: 0,
            error: String::new(),
        })
    }

    pub fn letters(&self) -> Vec<char> {
        match self.purpose {
            Purpose::Save => ('a'..='z').collect(),
            Purpose::Jump => self.store.marks.keys().copied().collect(),
        }
    }

    pub fn remove_selected(&mut self) -> Result<char> {
        let letter = self
            .letters()
            .get(self.cursor)
            .copied()
            .context("No saved bookmark is selected")?;
        self.store.remove(letter)?;
        self.cursor = self.cursor.min(self.letters().len().saturating_sub(1));
        Ok(letter)
    }

    pub fn title(&self) -> String {
        format!(
            "{} bookmark · {}",
            match self.purpose {
                Purpose::Save => "Set",
                Purpose::Jump => "Jump to",
            },
            self.store.scope_label()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};

    #[test]
    fn bookmarks_persist_and_separate_local_users_and_hosts() -> Result<()> {
        let root = files::temp_dir()?.join(format!(
            "vd-bookmarks-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let path = root.join("bookmarks.yaml");
        eprintln!("Writing bookmark fixtures {}", root.display());
        fs::create_dir(&root)?;
        let result = (|| -> Result<()> {
            let scopes = [
                Scope::Local,
                Scope::Ssh {
                    user: "alice".into(),
                    host: "same-host".into(),
                },
                Scope::Ssh {
                    user: "bob".into(),
                    host: "same-host".into(),
                },
                Scope::Ssh {
                    user: "alice".into(),
                    host: "other-host".into(),
                },
            ];
            let mut stores = scopes
                .iter()
                .map(|scope| Store::read(path.clone(), scope.clone()))
                .collect::<Result<Vec<_>>>()?;
            for (index, store) in stores.iter_mut().enumerate() {
                let directory = root.join(format!("folder-{index}"));
                fs::create_dir(&directory)?;
                store.save('a', &directory)?;
            }
            for (index, scope) in scopes.iter().enumerate() {
                let reloaded = Store::read(path.clone(), scope.clone())?;
                assert_eq!(
                    reloaded.marks,
                    BTreeMap::from([('a', root.join(format!("folder-{index}")))])
                );
            }
            stores[0].save('a', &root)?;
            for letter in 'b'..='z' {
                stores[0].save(letter, &root)?;
            }
            assert_eq!(Store::read(path.clone(), Scope::Local)?.marks.len(), 26);
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
            eprintln!("Reading bookmark fixture {}", path.display());
            let before = fs::read(&path)?;
            assert!(stores[0].save('A', &root).is_err());
            assert!(stores[0].save('a', Path::new("relative")).is_err());
            assert_eq!(fs::read(&path)?, before);
            assert_eq!(
                Store::read(path.clone(), scopes[1].clone())?.marks[&'a'],
                root.join("folder-1")
            );
            let barrier = Arc::new(Barrier::new(2));
            std::thread::scope(|threads| {
                let workers: Vec<_> = ['b', 'c']
                    .into_iter()
                    .map(|letter| {
                        let barrier = barrier.clone();
                        let path = path.clone();
                        let root = root.clone();
                        let scope = scopes[1].clone();
                        threads.spawn(move || -> Result<()> {
                            let mut store = Store::read(path, scope)?;
                            barrier.wait();
                            store.save(letter, &root)
                        })
                    })
                    .collect();
                for worker in workers {
                    worker.join().unwrap()?;
                }
                Ok::<_, anyhow::Error>(())
            })?;
            let merged = Store::read(path.clone(), scopes[1].clone())?;
            assert_eq!(merged.marks.len(), 3);
            assert_eq!(merged.marks[&'b'], root);
            assert_eq!(merged.marks[&'c'], root);
            stores[0].remove('a')?;
            assert!(
                !Store::read(path.clone(), Scope::Local)?
                    .marks
                    .contains_key(&'a')
            );
            // Remove through a stale snapshot; unrelated newer marks must survive.
            stores[1].remove('b')?;
            let reloaded = Store::read(path.clone(), scopes[1].clone())?;
            assert_eq!(reloaded.marks.len(), 2);
            assert_eq!(reloaded.marks[&'c'], root);
            assert_eq!(reloaded.marks[&'a'], root.join("folder-1"));
            for (index, scope) in scopes.iter().enumerate().skip(2) {
                assert_eq!(
                    Store::read(path.clone(), scope.clone())?.marks[&'a'],
                    root.join(format!("folder-{index}"))
                );
            }
            let before = fs::read(&path)?;
            assert!(stores[1].remove('z').is_err());
            assert!(stores[1].remove('A').is_err());
            assert_eq!(fs::read(&path)?, before);
            assert!(fs::read_dir(&root)?.all(|entry| {
                !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            }));
            for invalid in [
                "local: {}\nssh: {}\nunknown: true\n",
                "local: {A: /tmp}\nssh: {}\n",
                "local: {a: relative}\nssh: {}\n",
                "local: {}\nssh: {'': {alice: {a: /tmp}}}\n",
            ] {
                eprintln!("Writing invalid bookmark fixture {}", path.display());
                fs::write(&path, invalid)?;
                assert!(Store::read(path.clone(), Scope::Local).is_err());
                assert_eq!(fs::read_to_string(&path)?, invalid);
            }
            fs::write(&path, "x".repeat(MAX_BYTES as usize + 1))?;
            assert!(Store::read(path.clone(), Scope::Local).is_err());
            Ok(())
        })();
        eprintln!("Removing bookmark fixtures {}", root.display());
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn ssh_bookmark_scope_uses_resolved_user_and_hostname() -> Result<()> {
        let alice = Scope::from_ssh_config(
            "host alias-one\nuser alice\nhostname SHARED.EXAMPLE\nidentityfile /unused\n",
        )?;
        assert_eq!(
            alice,
            Scope::from_ssh_config("host alias-two\nuser alice\nhostname shared.example\n")?
        );
        assert_ne!(
            alice,
            Scope::from_ssh_config("host alias-one\nuser bob\nhostname shared.example\n")?
        );
        assert!(Scope::from_ssh_config("user alice\n").is_err());
        assert!(Scope::from_ssh_config("hostname shared.example\n").is_err());
        Ok(())
    }
}
