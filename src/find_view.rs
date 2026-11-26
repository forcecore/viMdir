//! Recursive result lifecycle, separate from ordinary directory search.
use super::*;
use crate::find::{Event as FindEvent, ISSUE_SAMPLES, Pattern, Scan, Summary};

impl App {
    pub(super) fn find_scanning(&self) -> bool {
        self.recursive
            .as_ref()
            .is_some_and(|view| view.scan.is_some())
    }

    pub(super) fn start_find(&mut self, pattern: Pattern) -> Result<()> {
        if self.recursive.is_some() {
            self.restart_find(pattern)?;
            self.selected.clear();
            self.search.clear();
            if let Some(view) = &mut self.recursive {
                view.resume_cursor = None;
                view.horizontal = 0;
            }
            return Ok(());
        }
        let scan = Scan::start(crate::find::Request {
            root: self.cwd.clone(),
            pattern: pattern.clone(),
            hidden: self.hidden,
            remote: self.remote.clone(),
        })?;
        self.open_find(FindQuery::Glob(pattern), Some(scan));
        Ok(())
    }

    fn open_find(&mut self, query: FindQuery, scan: Option<Scan>) {
        self.restore_find();
        self.reader.cancel();
        self.loading = None;
        self.visual = None;
        self.search_snapshot = None;
        let original = DirectorySnapshot {
            entries: std::mem::take(&mut self.entries),
            selected: std::mem::take(&mut self.selected),
            cursor: self.cursor,
            columns: self.columns,
            search: std::mem::take(&mut self.search),
            search_results: self.search_results,
            limited: self.limited,
            sort: self.sort,
            reverse: self.reverse,
        };
        self.recursive = Some(FindView {
            query,
            scan,
            summary: Summary::default(),
            stopped: false,
            horizontal: 0,
            no_hits_pending: false,
            resume_cursor: None,
            original,
        });
        self.columns = 1;
        self.cursor = 0;
        self.sort = Sort::Name;
        self.reverse = false;
        self.limited = false;
        self.search_results = false;
        self.status.clear();
    }

    pub(super) fn restart_find(&mut self, pattern: Pattern) -> Result<()> {
        let resume_cursor = self
            .entries
            .get(self.cursor)
            .map(|entry| entry.path.clone());
        let view = self
            .recursive
            .as_mut()
            .context("Recursive find view missing")?;
        view.scan = None;
        // A failed replacement must retain collected hits as partial results.
        view.stopped = true;
        view.no_hits_pending = false;
        let scan = Scan::start(crate::find::Request {
            root: self.cwd.clone(),
            pattern: pattern.clone(),
            hidden: self.hidden,
            remote: self.remote.clone(),
        })?;
        view.query = FindQuery::Glob(pattern);
        view.scan = Some(scan);
        view.summary = Summary::default();
        view.stopped = false;
        view.resume_cursor = resume_cursor;
        self.entries.clear();
        self.cursor = 0;
        self.visual = None;
        self.status.clear();
        Ok(())
    }

    pub(super) fn show_shell_find(&mut self, results: shell_find::Results) {
        self.open_find(FindQuery::Shell(results.command), None);
        self.entries = results.entries;
        let view = self.recursive.as_mut().expect("opened find view");
        view.stopped = results.interrupted;
        view.no_hits_pending = self.entries.is_empty()
            && results.summary.errors == 0
            && !results.summary.limited
            && !results.interrupted;
        view.summary = results.summary;
        self.sort_find_hits();
        self.present_find_notice();
    }

    pub(super) fn refresh_shell_find(&mut self) -> Result<()> {
        let view = self.recursive.as_mut().context("Find view missing")?;
        let mut refreshed = Vec::with_capacity(self.entries.len());
        view.resume_cursor = self
            .entries
            .get(self.cursor)
            .map(|entry| entry.path.clone());
        for entry in &self.entries {
            match shell_find::read_entry(&entry.path) {
                Ok(entry) => refreshed.push(entry),
                Err(error)
                    if error.downcast_ref::<io::Error>().is_some_and(|err| {
                        matches!(
                            err.kind(),
                            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                        )
                    }) => {} // A completed file action can remove a captured path.
                Err(error) => {
                    logging::error(
                        Group::Navigation,
                        &format!("[VIMDIR-15] {error:#}"),
                        &entry.path,
                    )?;
                    view.summary.errors += 1;
                    if view.summary.issues.len() < ISSUE_SAMPLES {
                        view.summary
                            .issues
                            .push(format!("{}: {error:#}", entry.path.display()));
                    }
                }
            }
        }
        self.entries = refreshed;
        self.sort_find_hits();
        Ok(())
    }

    pub(super) fn restore_find(&mut self) {
        let Some(view) = self.recursive.take() else {
            return;
        };
        let original = view.original;
        self.entries = original.entries;
        self.selected = original.selected;
        self.cursor = original.cursor;
        self.columns = original.columns;
        self.search = original.search;
        self.search_results = original.search_results;
        self.limited = original.limited;
        self.sort = original.sort;
        self.reverse = original.reverse;
        self.visual = None;
        self.status = "Directory view restored".into();
    }

    pub(super) fn stop_find(&mut self) {
        let Some(view) = &mut self.recursive else {
            return;
        };
        view.scan = None;
        view.stopped = true;
        self.sort_find_hits();
        self.status = "Scan stopped; collected results retained".into();
    }

    fn sort_find_hits(&mut self) {
        let cursor_path = self
            .recursive
            .as_mut()
            .and_then(|view| view.resume_cursor.take())
            .or_else(|| {
                self.entries
                    .get(self.cursor)
                    .map(|entry| entry.path.clone())
            });
        self.entries.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Name => a.path.cmp(&b.path),
                Sort::Extension => a.path.extension().cmp(&b.path.extension()),
                Sort::Size => a.size_bytes.cmp(&b.size_bytes),
                Sort::Modified => a.modified.cmp(&b.modified),
            }
            .then_with(|| a.path.cmp(&b.path));
            if self.reverse { order.reverse() } else { order }
        });
        self.cursor = cursor_path
            .and_then(|path| self.entries.iter().position(|entry| entry.path == path))
            .unwrap_or(0);
        let paths: HashSet<&Path> = self
            .entries
            .iter()
            .map(|entry| entry.path.as_path())
            .collect();
        self.selected.retain(|path| paths.contains(path.as_path()));
    }

    pub(super) fn poll_find(&mut self) -> Result<()> {
        self.present_find_notice();
        let Some(view) = &mut self.recursive else {
            return Ok(());
        };
        let Some(scan) = &view.scan else {
            return Ok(());
        };
        let mut done = None;
        for _ in 0..256 {
            match scan.events.try_recv() {
                Ok(FindEvent::Hit(entry)) => {
                    view.summary.hits += 1;
                    self.entries.push(entry);
                }
                Ok(FindEvent::Progress(visited)) => view.summary.visited = visited,
                Ok(FindEvent::Issue(sample)) => {
                    view.summary.errors += 1;
                    if let Some(sample) = sample {
                        view.summary.issues.push(sample);
                    }
                }
                Ok(FindEvent::Done(summary)) => {
                    done = Some(summary);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    view.summary.errors += 1;
                    view.summary
                        .issues
                        .push("Find worker stopped without a completion report".into());
                    done = Some(std::mem::take(&mut view.summary));
                    break;
                }
            }
        }
        if let Some(summary) = done {
            view.no_hits_pending =
                self.entries.is_empty() && summary.errors == 0 && !summary.limited;
            view.summary = summary;
            view.scan = None;
            if self.status.starts_with("Find is scanning") {
                self.status.clear();
            }
            self.sort_find_hits();
            self.present_find_notice();
        }
        Ok(())
    }

    fn present_find_notice(&mut self) {
        if self.modal.is_some() {
            return;
        }
        let Some(view) = &mut self.recursive else {
            return;
        };
        if std::mem::take(&mut view.no_hits_pending) {
            self.modal = Some(Modal::FindNoHits);
        }
    }

    pub(super) fn find_status(&self, view: &FindView) -> String {
        let phase = if view.scan.is_some() {
            "Find scanning · Esc stops"
        } else if view.stopped && view.summary.limited {
            "Find stopped · LIMIT 5000 · partial results"
        } else if view.stopped {
            "Find stopped · partial results"
        } else if view.summary.limited {
            "Find LIMIT 5000 · partial results"
        } else if view.summary.errors > 0 {
            "Find incomplete"
        } else {
            "Find complete"
        };
        format!(
            "{phase} · {} hits · {} examined · {} errors{} · {}",
            self.entries.len(),
            view.summary.visited,
            view.summary.errors,
            if view.summary.errors > 0 {
                " (F12: Find errors)"
            } else {
                ""
            },
            self.status
        )
    }

    pub(super) fn reveal_find_hit(&mut self) -> Result<()> {
        let Some(target) = self.entries.get(self.cursor).cloned() else {
            return Ok(());
        };
        let parent = target
            .path
            .parent()
            .context("Find hit has no parent directory")?
            .to_path_buf();
        self.restore_find();
        self.load(parent, LoadKind::Reveal(target), String::new())
    }

    pub(super) fn find_errors(&mut self) {
        let Some(view) = &self.recursive else {
            return;
        };
        let text = format!(
            "{} scan errors; first {} shown. {}\n\n{}\n\nEsc to return",
            view.summary.errors,
            view.summary.issues.len(),
            crate::logging::error_notice(),
            view.summary.issues.join("\n\n")
        );
        self.view("Recursive find errors".into(), text);
    }
}
