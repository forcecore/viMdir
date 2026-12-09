mod app;
mod archive;
mod bookmarks;
mod compress;
mod config;
mod connections;
mod file_colors;
mod file_info;
mod files;
mod find;
mod listing;
mod logging;
mod menu;
mod preview;
mod remote;
mod shell_find;
mod tree;
mod ui;

fn main() -> anyhow::Result<()> {
    let result = app::run();
    if let Err(error) = &result {
        // Startup/config failures still reach stderr when no logger is available.
        logging::error(
            logging::Group::App,
            &format!("[VIMDIR-1] Fatal: {error:#}"),
            std::path::Path::new("."),
        )?;
    }
    if let Some(path) = logging::path() {
        eprintln!("vimdir log: {}", path.display());
    }
    result
}
