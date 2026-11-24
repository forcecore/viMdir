//! Lazy directory tree for MCD. Filesystem reads happen only when opening a branch.
use crate::logging::{self, Group};
use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::{
    fs,
    path::{Path, PathBuf},
};

// A pathological directory must produce an explicit error rather than exhaust memory.
const MAX_VISIBLE_NODES: usize = 5_000;

pub struct Node {
    pub path: PathBuf,
    pub depth: usize,
    pub expanded: bool,
}

impl Node {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".into())
    }
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub cursor: usize,
    pub search: String,
    pub message: String,
    pub hidden: bool,
    location: PathBuf,
    search_origin: Option<(usize, String)>,
    pending_g: bool,
}

pub enum Command {
    Stay,
    Cancel,
    Choose(PathBuf),
}

impl Tree {
    pub fn open(cwd: &Path, hidden: bool) -> Result<Self> {
        // MCD intentionally excludes symlinks; locate the physical branch when
        // the file browser was entered through a logical symlink path.
        logging::trace(Group::Navigation, "READ MCD location", cwd)?;
        let cwd = cwd.canonicalize()?;
        let mut tree = Self {
            nodes: vec![Node {
                path: PathBuf::from("/"),
                depth: 0,
                expanded: false,
            }],
            cursor: 0,
            search: String::new(),
            message: String::new(),
            hidden,
            location: cwd.clone(),
            search_origin: None,
            pending_g: false,
        };
        // Open only ancestors and the current branch, keeping siblings visible.
        let ancestors: Vec<_> = cwd.ancestors().collect();
        for ancestor in ancestors.into_iter().rev() {
            tree.cursor = tree
                .nodes
                .iter()
                .position(|node| node.path == ancestor)
                .with_context(|| {
                    format!(
                        "Directory disappeared while opening MCD: {}",
                        ancestor.display()
                    )
                })?;
            tree.expand()?;
        }
        Ok(tree)
    }

    fn subtree_end(&self) -> usize {
        let depth = self.nodes[self.cursor].depth;
        (self.cursor + 1..self.nodes.len())
            .find(|&i| self.nodes[i].depth <= depth)
            .unwrap_or(self.nodes.len())
    }

    fn children(&self) -> Result<Vec<Node>> {
        let node = &self.nodes[self.cursor];
        logging::trace(Group::Navigation, "READ MCD branch", &node.path)?;
        let mut children = Vec::new();
        let retained = self.nodes.len() - (self.subtree_end() - self.cursor - 1);
        for entry in fs::read_dir(&node.path)
            .with_context(|| format!("Read MCD branch {}", node.path.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            // Retain hidden ancestors needed to show the current location.
            if !self.hidden
                && entry.file_name().as_encoded_bytes().starts_with(b".")
                && !self.location.starts_with(&path)
            {
                continue;
            }
            // Do not traverse symlinks: a link to an ancestor would create a cycle.
            if !entry.file_type()?.is_dir() {
                continue;
            }
            if retained + children.len() >= MAX_VISIBLE_NODES {
                bail!(
                    "MCD limit of {MAX_VISIBLE_NODES} visible directories reached; collapse branches first"
                );
            }
            children.push(Node {
                path,
                depth: node.depth + 1,
                expanded: false,
            });
        }
        children.sort_by_cached_key(|n| (n.name().to_lowercase(), n.path.clone()));
        Ok(children)
    }

    fn reload(&mut self) -> Result<()> {
        // Read before changing the visible tree so failures preserve the current branch.
        let children = self.children()?;
        self.message = if children.is_empty() {
            "No subdirectories".into()
        } else {
            String::new()
        };
        let end = self.subtree_end();
        self.nodes.splice(self.cursor + 1..end, children);
        self.nodes[self.cursor].expanded = true;
        Ok(())
    }

    fn expand(&mut self) -> Result<()> {
        if self.nodes[self.cursor].expanded {
            return Ok(());
        }
        self.reload()
    }

    fn collapse(&mut self) {
        let end = self.subtree_end();
        self.nodes.drain(self.cursor + 1..end);
        self.nodes[self.cursor].expanded = false;
    }

    fn parent(&mut self) {
        let depth = self.nodes[self.cursor].depth;
        if let Some(index) = (0..self.cursor)
            .rev()
            .find(|&i| self.nodes[i].depth < depth)
        {
            self.cursor = index;
        }
    }

    fn find(&mut self, start: usize) {
        let pattern = self.search.to_lowercase();
        if pattern.is_empty() {
            return;
        }
        for delta in 0..self.nodes.len() {
            let index = (start + delta) % self.nodes.len();
            if self.nodes[index].name().to_lowercase().contains(&pattern) {
                self.cursor = index;
                self.message.clear();
                return;
            }
        }
        self.message = format!("No match in expanded branches: {}", self.search);
    }

    pub fn searching(&self) -> bool {
        self.search_origin.is_some()
    }

    fn find_previous(&mut self) {
        if self.search.is_empty() {
            return;
        }
        let pattern = self.search.to_lowercase();
        let count = self.nodes.len();
        for delta in 1..=count {
            let index = (self.cursor + count - delta % count) % count;
            if self.nodes[index].name().to_lowercase().contains(&pattern) {
                self.cursor = index;
                return;
            }
        }
        self.message = format!("No match in expanded branches: {}", self.search);
    }

    pub fn key(&mut self, key: KeyEvent, page_rows: usize) -> Result<Command> {
        self.message.clear();
        if let Some((original_cursor, original_search)) = self.search_origin.take() {
            match key.code {
                K::Esc | K::Backspace if key.code == K::Esc || self.search.is_empty() => {
                    self.cursor = original_cursor;
                    self.search = original_search;
                    return Ok(Command::Stay);
                }
                K::Enter => {
                    if !self.search.is_empty() {
                        self.find(0);
                        if self.message.starts_with("No match") {
                            self.cursor = original_cursor;
                        }
                    }
                    return Ok(Command::Stay);
                }
                K::Backspace => {
                    self.search.pop();
                }
                K::Char('u') if key.modifiers.contains(M::CONTROL) => self.search.clear(),
                K::Char(c) if !key.modifiers.intersects(M::ALT | M::CONTROL) => self.search.push(c),
                _ => {}
            }
            if self.search.is_empty() {
                self.cursor = original_cursor;
            } else {
                self.find(0);
                if self.message.starts_with("No match") {
                    self.cursor = original_cursor;
                }
            }
            self.search_origin = Some((original_cursor, original_search));
            return Ok(Command::Stay);
        }
        if self.pending_g {
            self.pending_g = false;
            if key.code == K::Char('g') && !key.modifiers.intersects(M::ALT | M::CONTROL) {
                self.cursor = 0;
                return Ok(Command::Stay);
            }
        }
        if key.modifiers.contains(M::CONTROL) {
            match key.code {
                K::Char('l') => self.find(self.cursor + 1),
                K::Char('d') => {
                    self.cursor = (self.cursor + (page_rows / 2).max(1)).min(self.nodes.len() - 1)
                }
                K::Char('u') => self.cursor = self.cursor.saturating_sub((page_rows / 2).max(1)),
                _ => {}
            }
            return Ok(Command::Stay);
        }
        if key.modifiers.contains(M::ALT) {
            return Ok(Command::Stay);
        }
        match key.code {
            K::Esc | K::F(10) => return Ok(Command::Cancel),
            K::Enter => return Ok(Command::Choose(self.nodes[self.cursor].path.clone())),
            K::Up | K::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            K::Down | K::Char('j') => self.cursor = (self.cursor + 1).min(self.nodes.len() - 1),
            K::Home | K::Char('\\') => self.cursor = 0,
            K::End | K::Char('G') => self.cursor = self.nodes.len() - 1,
            K::Char('g') => self.pending_g = true,
            K::Char('n') => self.find(self.cursor + 1),
            K::Char('N') => self.find_previous(),
            K::Char('/') => {
                self.search_origin = Some((self.cursor, std::mem::take(&mut self.search)))
            }
            K::PageUp => self.cursor = self.cursor.saturating_sub(page_rows),
            K::PageDown => self.cursor = (self.cursor + page_rows).min(self.nodes.len() - 1),
            K::Right | K::Char('l') => {
                if !self.nodes[self.cursor].expanded {
                    self.expand()?;
                } else if self.cursor + 1 < self.subtree_end() {
                    self.cursor += 1;
                }
            }
            K::Left | K::Char('h') => {
                if self.nodes[self.cursor].expanded {
                    self.collapse();
                } else {
                    self.parent();
                }
            }
            K::Char('+') => self.expand()?,
            K::Char('-') => self.collapse(),
            K::Char('.') => self.parent(),
            K::Backspace => self.parent(),
            K::Char(' ') => self.find(self.cursor + 1),
            K::F(2) | K::F(5) => self.reload()?,
            _ => {}
        }
        Ok(Command::Stay)
    }
}
