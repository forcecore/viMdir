mod app;
mod files;
mod tree;
mod ui;

fn main() -> anyhow::Result<()> {
    app::run()
}
