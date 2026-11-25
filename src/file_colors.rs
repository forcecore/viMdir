//! Shared filename colors for local, SFTP, and recursive listings; no filesystem I/O.
use crate::files::Entry;
use lscolors::{Indicator, LsColors};
use ratatui::{
    backend::FromCrossterm,
    style::{Color, Style},
};
use std::sync::OnceLock;

pub fn base() -> Style {
    Style::default().fg(Color::Reset).bg(Color::Reset)
}

pub fn entry_style(entry: &Entry) -> Style {
    static COLORS: OnceLock<LsColors> = OnceLock::new();
    style(
        COLORS.get_or_init(|| LsColors::from_env().unwrap_or_default()),
        entry,
    )
}

fn style(colors: &LsColors, entry: &Entry) -> Style {
    let indicator = if entry.dangling_link {
        Indicator::OrphanedSymbolicLink
    } else if entry.link {
        Indicator::SymbolicLink
    } else if entry.directory {
        Indicator::Directory
    } else if entry.executable && colors.has_explicit_style_for(Indicator::ExecutableFile) {
        Indicator::ExecutableFile
    } else {
        Indicator::RegularFile
    };
    let color = if indicator == Indicator::RegularFile {
        colors
            .style_for_str(&entry.name)
            .or_else(|| colors.style_for_indicator(indicator))
    } else {
        colors.style_for_indicator(indicator)
    };
    color
        .map(|color| base().patch(Style::from_crossterm(color.to_crossterm_style())))
        .unwrap_or_else(base)
}
