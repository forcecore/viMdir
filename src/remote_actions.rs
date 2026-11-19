//! Two-pane orchestration; each App keeps its own ordinary browser state.
use super::*;

impl App {
    pub(super) fn submit_connection(
        &mut self,
        terminal: &mut Screen,
        mut prompt: ConnectionPrompt,
    ) -> Result<()> {
        if let Err(error) = self.connect_remote(terminal, &prompt.text) {
            let causes = error
                .chain()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            prompt.error = format!("Connection failed:\n{causes}");
            files::trace(
                &format!("[VIMDIR-9] Connection prompt: {error:#}"),
                &self.cwd,
            )?;
            self.modal = Some(Modal::Connect(prompt));
            return Ok(());
        }
        if let Err(error) = prompt.remember() {
            files::trace(
                &format!("[VIMDIR-12] Save connection history: {error:#}"),
                prompt.history_path(),
            )?;
            self.view("Connected; history not saved".into(), format!("[VIMDIR-12] {error:#}\n\nConnection is open. Check permissions for {}.\n\nEsc to return", prompt.history_path().display()));
        }
        Ok(())
    }

    pub(super) fn quit_or_close_remote(&mut self) {
        if self.peer.is_some() {
            self.modal = Some(Modal::CloseRemote { confirm: false });
        } else {
            self.quit = true;
        }
    }
    pub fn connection(&self) -> Result<Arc<Remote>> {
        self.remote
            .clone()
            .or_else(|| self.peer.as_ref().and_then(|peer| peer.remote.clone()))
            .context("No SFTP connection")
    }

    pub fn endpoint_label(&self) -> String {
        self.remote
            .as_ref()
            .map(|remote| remote.host.clone())
            .unwrap_or_else(|| "Local".into())
    }

    pub fn local_cwd(&self) -> &Path {
        if self.remote.is_some() {
            &self
                .peer
                .as_ref()
                .expect("Remote browser always has a local peer")
                .cwd
        } else {
            &self.cwd
        }
    }

    pub(super) fn connect_remote(&mut self, terminal: &mut Screen, text: &str) -> Result<()> {
        let words = connections::target(text)?;
        disable_raw_mode()?;
        terminal.show_cursor()?;
        execute!(io::stdout(), LeaveAlternateScreen)?;
        eprintln!("Connecting to {} with OpenSSH...", words[0]);
        let result = (|| -> Result<_> {
            let remote = Remote::connect(&words[0])?;
            let path = words
                .get(1)
                .map(|path| remote.home.join(path))
                .unwrap_or_else(|| remote.home.clone());
            remote.check_directory(&path)?;
            Ok((remote, path))
        })();
        enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen)?;
        terminal.clear()?;
        let (remote, path) = result?;
        let mut browser = App::new(
            remote.home.clone(),
            self.log_path.clone(),
            self.config.clone(),
        );
        browser.remote = Some(remote);
        browser.reader = Reader::remote();
        browser.columns = 1;
        browser.navigate(path)?;
        self.previous_columns = self.columns;
        self.columns = 1;
        self.peer = Some(Box::new(browser));
        let mut peer = self.peer.take().unwrap();
        std::mem::swap(self, &mut peer);
        self.peer = Some(peer);
        self.status =
            "SFTP connected · Tab: switch pane · s: disconnect · c: copy · R: rsync".into();
        Ok(())
    }

    pub(super) fn disconnect_remote(&mut self) -> Result<()> {
        if self.remote.is_some() {
            let local = self.peer.take().context("Local pane missing")?;
            self.reader.cancel();
            *self = *local;
        } else if let Some(remote) = self.peer.take() {
            remote.reader.cancel();
        }
        self.columns = self.previous_columns;
        self.status = "SFTP disconnected".into();
        Ok(())
    }

    pub(super) fn confirm_transfer(&mut self) -> Result<()> {
        let peer = self.peer.as_ref().context("Destination pane missing")?;
        if peer.busy() {
            bail!("Wait for the destination directory to finish loading");
        }
        let paths = self.targets();
        if paths.is_empty() {
            bail!("Mark files/folders or highlight an entry to copy");
        }
        if self.recursive.is_some() {
            crate::find::validate_sources(&paths, &self.entries)?;
            crate::find::validate_names(&paths)?;
        }
        let destination = peer.cwd.clone();
        let scope = peer
            .remote
            .as_ref()
            .map(|remote| remote.bookmark_scope.clone())
            .unwrap_or(BookmarkScope::Local);
        let bookmarks = crate::bookmarks::Store::load(scope)
            .context("[VIMDIR-13] Load destination bookmarks")?
            .marks
            .into_iter()
            .collect();
        let mut input = InputDialog {
            action: Action::Copy,
            title: if self.remote.is_some() {
                "Copy to local directory (download)"
            } else {
                "Copy to remote directory (upload)"
            }
            .into(),
            text: String::new(),
            error: String::new(),
            hint: "Enter: review transfer confirmation".into(),
            bookmarks,
            bookmark_cursor: None,
        };
        input.set_directory(&destination)?;
        self.visual = None;
        self.pending = paths;
        self.modal = Some(Modal::Input(input));
        Ok(())
    }

    pub(super) fn confirm_sync(&mut self) -> Result<()> {
        let peer = self.peer.as_ref().context("Remote pane missing")?;
        if peer.busy() {
            bail!("Wait for both directories to finish loading");
        }
        let source = self
            .entries
            .get(self.cursor)
            .filter(|entry| entry.directory && !entry.parent)
            .context("Highlight a directory in each pane to synchronize")?;
        let target = peer
            .entries
            .get(peer.cursor)
            .filter(|entry| entry.directory && !entry.parent)
            .context("Highlight a directory in each pane to synchronize")?;
        let (local, remote, direction) = if self.remote.is_some() {
            (
                target.path.clone(),
                source.path.clone(),
                Direction::Download,
            )
        } else {
            (source.path.clone(), target.path.clone(), Direction::Upload)
        };
        self.modal = Some(Modal::Sync(SyncDialog {
            local,
            remote,
            direction,
            archive: true,
            update: true,
            compress: true,
            delete: false,
            cursor: 7,
        }));
        Ok(())
    }

    pub(super) fn start_remote_job(&mut self, description: &str, task: Task) -> Result<()> {
        self.status = "Starting operation".into();
        self.job = Some(self.connection()?.job(description.into(), task)?);
        Ok(())
    }
}
