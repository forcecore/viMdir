mod app;
mod bookmarks;
mod compress;
mod config;
mod connections;
mod file_colors;
mod file_info;
mod files;
mod find;
mod listing;
mod menu;
mod preview;
mod remote;
mod tree;
mod ui;

fn main() -> anyhow::Result<()> {
    app::run()
}
