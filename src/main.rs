mod app;
mod files;
mod listing;
mod tree;
mod ui;

fn main() -> anyhow::Result<()> {
    app::run()
}
