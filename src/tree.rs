//! Lazy directory tree for MCD. Filesystem reads happen only when opening a branch.
use crate::files;
use anyhow::{Context, Result, bail};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// A pathological directory must produce an explicit error rather than exhaust memory.
const MAX_VISIBLE_NODES: usize = 50_000;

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
    search_at: Instant,
}

pub enum Command {
    Stay,
    Cancel,
    Choose(PathBuf),
}

impl Tree {
    pub fn open(cwd: &Path) -> Result<Self> {
        let mut tree = Self {
            nodes: vec![Node {
                path: PathBuf::from("/"),
                depth: 0,
                expanded: false,
            }],
            cursor: 0,
            search: String::new(),
            message: String::new(),
            search_at: Instant::now(),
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
        files::trace("READ MCD branch", &node.path)?;
        let mut children = Vec::new();
        let retained = self.nodes.len() - (self.subtree_end() - self.cursor - 1);
        for entry in fs::read_dir(&node.path)
            .with_context(|| format!("Read MCD branch {}", node.path.display()))?
        {
            let entry = entry?;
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
                path: entry.path(),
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
        let prefix = self.search.to_lowercase();
        for delta in 0..self.nodes.len() {
            let index = (start + delta) % self.nodes.len();
            if self.nodes[index].name().to_lowercase().starts_with(&prefix) {
                self.cursor = index;
                self.message.clear();
                return;
            }
        }
        self.message = format!("No match in expanded branches: {}", self.search);
    }

    pub fn key(&mut self, key: KeyEvent, page_rows: usize) -> Result<Command> {
        self.message.clear();
        if key.modifiers.contains(M::CONTROL) {
            if key.code == K::Char('l') {
                self.find(self.cursor + 1);
            }
            return Ok(Command::Stay);
        }
        if key.modifiers.contains(M::ALT) {
            return Ok(Command::Stay);
        }
        match key.code {
            K::Esc | K::F(10) => return Ok(Command::Cancel),
            K::Enter => return Ok(Command::Choose(self.nodes[self.cursor].path.clone())),
            K::Up => self.cursor = self.cursor.saturating_sub(1),
            K::Down => self.cursor = (self.cursor + 1).min(self.nodes.len() - 1),
            K::Home | K::Char('\\') => self.cursor = 0,
            K::End => self.cursor = self.nodes.len() - 1,
            K::PageUp => self.cursor = self.cursor.saturating_sub(page_rows),
            K::PageDown => self.cursor = (self.cursor + page_rows).min(self.nodes.len() - 1),
            K::Right => {
                if !self.nodes[self.cursor].expanded {
                    self.expand()?;
                } else if self.cursor + 1 < self.subtree_end() {
                    self.cursor += 1;
                }
            }
            K::Left => {
                if self.nodes[self.cursor].expanded {
                    self.collapse();
                } else {
                    self.parent();
                }
            }
            K::Char('+') => self.expand()?,
            K::Char('-') => self.collapse(),
            K::Char('.') => self.parent(),
            K::Backspace if self.search.is_empty() => self.parent(),
            K::Backspace => {
                self.search.pop();
                self.find(0);
            }
            K::Char(' ') => self.find(self.cursor + 1),
            K::F(2) | K::F(5) => self.reload()?,
            K::Char(c) => {
                if self.search_at.elapsed() > Duration::from_secs(2) {
                    self.search.clear();
                }
                self.search_at = Instant::now();
                self.search.push(c);
                self.find(0);
            }
            _ => {}
        }
        Ok(Command::Stay)
    }
}
