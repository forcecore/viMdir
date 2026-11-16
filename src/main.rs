mod app;
mod compress;
mod config;
mod files;
mod listing;
mod remote;
mod tree;
mod ui;

fn main() -> anyhow::Result<()> {
    app::run()
}
