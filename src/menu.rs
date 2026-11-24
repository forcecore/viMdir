//! Commands offered by F12, filtered for the active pane.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, PartialEq)]
pub enum Context {
    Local,
    ConnectedLocal,
    Remote,
}

#[derive(Clone, Copy)]
pub enum Command {
    Copy,
    Move,
    Rename,
    Mkdir,
    Trash,
    View,
    ChangeDirectory,
    Shell,
    Help,
    Quit,
    Tree,
    Connection,
    SaveBookmark,
    JumpBookmark,
    Sync,
    SwitchPane,
    Compress,
    Extract,
    Delete,
    Edit,
    Refresh,
    Information,
    Search,
    RecursiveFind,
    FindErrors,
    NextMatch,
    PreviousMatch,
    Mark,
    Visual,
    Invert,
    ToggleAll,
    Select,
    Deselect,
    Clear,
    Hidden,
    SortName,
    SortExtension,
    SortSize,
    SortModified,
    Reverse,
    OneColumn,
    TwoColumns,
    Parent,
    Home,
    Root,
    Back,
    Forward,
    Prompt,
    Exit,
    Suspend,
}

pub enum Binding {
    Key(KeyEvent),
    ChangeDirectory,
    RecursiveFind,
    FindErrors,
}

impl Command {
    const ALL: &[Self] = &[
        Self::Copy,
        Self::Move,
        Self::Rename,
        Self::Mkdir,
        Self::Trash,
        Self::View,
        Self::ChangeDirectory,
        Self::Shell,
        Self::Help,
        Self::Quit,
        Self::Tree,
        Self::Connection,
        Self::SaveBookmark,
        Self::JumpBookmark,
        Self::Sync,
        Self::SwitchPane,
        Self::Compress,
        Self::Extract,
        Self::Delete,
        Self::Edit,
        Self::Refresh,
        Self::Information,
        Self::Search,
        Self::RecursiveFind,
        Self::FindErrors,
        Self::NextMatch,
        Self::PreviousMatch,
        Self::Mark,
        Self::Visual,
        Self::Invert,
        Self::ToggleAll,
        Self::Select,
        Self::Deselect,
        Self::Clear,
        Self::Hidden,
        Self::SortName,
        Self::SortExtension,
        Self::SortSize,
        Self::SortModified,
        Self::Reverse,
        Self::OneColumn,
        Self::TwoColumns,
        Self::Parent,
        Self::Home,
        Self::Root,
        Self::Back,
        Self::Forward,
        Self::Prompt,
        Self::Exit,
        Self::Suspend,
    ];

    pub fn available(context: Context) -> Vec<Self> {
        Self::ALL
            .iter()
            .copied()
            .filter(|command| match command {
                Self::Trash
                | Self::Shell
                | Self::Tree
                | Self::Compress
                | Self::Extract
                | Self::Edit => context != Context::Remote,
                Self::Sync | Self::SwitchPane => context != Context::Local,
                Self::OneColumn | Self::TwoColumns => context == Context::Local,
                _ => true,
            })
            .collect()
    }

    pub fn label(self, context: Context) -> (&'static str, &'static str) {
        match self {
            Self::Copy => (
                match context {
                    Context::Local => "Copy / bookmark destination",
                    Context::ConnectedLocal => "Copy to remote (upload) / bookmark destination",
                    Context::Remote => "Copy to local (download) / bookmark destination",
                },
                "c / Insert",
            ),
            Self::Move => ("Move / bookmark destination", "M / F6"),
            Self::SaveBookmark => ("Set directory bookmark / delete", "m"),
            Self::JumpBookmark => ("Jump to directory bookmark / delete", "'"),
            Self::Rename => ("Rename", "r / F2"),
            Self::Mkdir => ("Make directory", "F7"),
            Self::Trash => ("Move to trash", "d / F8"),
            Self::View => ("View", "F3"),
            Self::ChangeDirectory => ("Change directory", ":cd"),
            Self::Shell => ("Shell command", "!"),
            Self::Help => ("Help (keys, confirmations, colors, logging)", "F1"),
            Self::Quit => (
                if context == Context::Local {
                    "Exit to shell"
                } else {
                    "Close SSH/SFTP (confirm)"
                },
                "q",
            ),
            Self::Tree => ("MCD tree (browser hidden setting)", "F10"),
            Self::Connection => (
                if context == Context::Local {
                    "Connect SSH/SFTP"
                } else {
                    "Disconnect SSH/SFTP"
                },
                if context == Context::Local {
                    "s / :ssh DEST"
                } else {
                    "s"
                },
            ),
            Self::Sync => ("Synchronize directories (rsync)", "R / :rsync"),
            Self::SwitchPane => ("Switch pane", "Tab"),
            Self::Compress => ("Compress with Ark", "C"),
            Self::Extract => ("Extract archives with Ark", "x"),
            Self::Delete => ("Permanently delete (confirm)", "D / Shift+Delete"),
            Self::Edit => ("Edit with external editor", "F4"),
            Self::Refresh => ("Refresh", "F5 / Ctrl+R"),
            Self::Information => ("File information + optional type", "F9"),
            Self::Search => ("Search filenames", "/ · Empty Backspace exits"),
            Self::RecursiveFind => ("Recursive find (glob; warns if empty)", ":fd PATTERN"),
            Self::FindErrors => ("Find errors", ""),
            Self::NextMatch => ("Next search match", "n"),
            Self::PreviousMatch => ("Previous search match", "N"),
            Self::Mark => ("Mark/unmark and advance", "Space"),
            Self::Visual => ("Start/end Visual selection", "v"),
            Self::Invert => ("Invert selection", "*"),
            Self::ToggleAll => ("Select all / clear all marks", "Ctrl+A"),
            Self::Select => ("Select wildcard", "+"),
            Self::Deselect => ("Deselect wildcard", "-"),
            Self::Clear => ("Clear marks/search; end Visual", "Esc"),
            Self::Hidden => ("Toggle hidden files", ". / Ctrl+H"),
            Self::SortName => ("Sort by name", "Alt+N"),
            Self::SortExtension => ("Sort by extension", "Alt+E"),
            Self::SortSize => ("Sort by size", "Alt+S"),
            Self::SortModified => ("Sort by modified time", "Alt+T"),
            Self::Reverse => ("Reverse sort order", "Alt+-"),
            Self::OneColumn => ("Columns: one", "Alt+1"),
            Self::TwoColumns => ("Columns: two", "Alt+2"),
            Self::Parent => ("Parent directory", "Backspace"),
            Self::Home => ("Home directory", "~ / |"),
            Self::Root => ("Root directory", "\\"),
            Self::Back => ("Back in directory history", "H"),
            Self::Forward => ("Forward in directory history", "L"),
            Self::Prompt => ("Vimdir command", ":"),
            Self::Exit => ("Exit vimdir to local shell", "Ctrl+Q"),
            Self::Suspend => ("Suspend to shell; fg resumes", "Ctrl+Z"),
        }
    }

    pub fn binding(self) -> Binding {
        use KeyCode as K;
        use KeyModifiers as M;
        let (code, modifiers) = match self {
            Self::ChangeDirectory => return Binding::ChangeDirectory,
            Self::RecursiveFind => return Binding::RecursiveFind,
            Self::FindErrors => return Binding::FindErrors,
            Self::Copy => (K::Char('c'), M::NONE),
            Self::Move => (K::Char('M'), M::NONE),
            Self::SaveBookmark => (K::Char('m'), M::NONE),
            Self::JumpBookmark => (K::Char('\''), M::NONE),
            Self::Rename => (K::Char('r'), M::NONE),
            Self::Mkdir => (K::F(7), M::NONE),
            Self::Trash => (K::Char('d'), M::NONE),
            Self::View => (K::F(3), M::NONE),
            Self::Shell => (K::Char('!'), M::NONE),
            Self::Help => (K::F(1), M::NONE),
            Self::Quit => (K::Char('q'), M::NONE),
            Self::Tree => (K::F(10), M::NONE),
            Self::Connection => (K::Char('s'), M::NONE),
            Self::Sync => (K::Char('R'), M::NONE),
            Self::SwitchPane => (K::Tab, M::NONE),
            Self::Compress => (K::Char('C'), M::NONE),
            Self::Extract => (K::Char('x'), M::NONE),
            Self::Delete => (K::Char('D'), M::NONE),
            Self::Edit => (K::F(4), M::NONE),
            Self::Refresh => (K::F(5), M::NONE),
            Self::Information => (K::F(9), M::NONE),
            Self::Search => (K::Char('/'), M::NONE),
            Self::NextMatch => (K::Char('n'), M::NONE),
            Self::PreviousMatch => (K::Char('N'), M::NONE),
            Self::Mark => (K::Char(' '), M::NONE),
            Self::Visual => (K::Char('v'), M::NONE),
            Self::Invert => (K::Char('*'), M::NONE),
            Self::ToggleAll => (K::Char('a'), M::CONTROL),
            Self::Select => (K::Char('+'), M::NONE),
            Self::Deselect => (K::Char('-'), M::NONE),
            Self::Clear => (K::Esc, M::NONE),
            Self::Hidden => (K::Char('.'), M::NONE),
            Self::SortName => (K::Char('n'), M::ALT),
            Self::SortExtension => (K::Char('e'), M::ALT),
            Self::SortSize => (K::Char('s'), M::ALT),
            Self::SortModified => (K::Char('t'), M::ALT),
            Self::Reverse => (K::Char('-'), M::ALT),
            Self::OneColumn => (K::Char('1'), M::ALT),
            Self::TwoColumns => (K::Char('2'), M::ALT),
            Self::Parent => (K::Backspace, M::NONE),
            Self::Home => (K::Char('~'), M::NONE),
            Self::Root => (K::Char('\\'), M::NONE),
            Self::Back => (K::Char('H'), M::NONE),
            Self::Forward => (K::Char('L'), M::NONE),
            Self::Prompt => (K::Char(':'), M::NONE),
            Self::Exit => (K::Char('q'), M::CONTROL),
            Self::Suspend => (K::Char('z'), M::CONTROL),
        };
        Binding::Key(KeyEvent::new(code, modifiers))
    }
}
