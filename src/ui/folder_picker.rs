//! Full screen folder picker built on ratatui.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph};

const HELP: &str =
    "↑/↓ move · Enter/→ open · Backspace/← up · Space choose current folder · q/Esc cancel";

pub struct FolderPicker {
    title: String,
    current_dir: PathBuf,
    /// Subdirectories of `current_dir`, sorted by name. Index 0 is the parent, if any.
    entries: Vec<PathBuf>,
    has_parent: bool,
    state: ListState,
}

impl FolderPicker {
    pub fn new(title: impl Into<String>, start_dir: &Path) -> Self {
        let mut picker = Self {
            title: title.into(),
            current_dir: start_dir.to_path_buf(),
            entries: Vec::new(),
            has_parent: false,
            state: ListState::default(),
        };
        picker.refresh();
        picker
    }

    /// Shows the picker until the user chooses a folder (`Some`) or cancels (`None`).
    pub fn run(mut self) -> io::Result<Option<PathBuf>> {
        let _guard = TerminalGuard::enter()?;
        let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;

        loop {
            terminal.draw(|frame| self.draw(frame))?;

            if !event::poll(Duration::from_millis(100))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
                KeyCode::Char(' ') => return Ok(Some(self.current_dir)),
                KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
                KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
                KeyCode::Enter | KeyCode::Right => self.open_selected(),
                KeyCode::Backspace | KeyCode::Left => self.go_up(),
                _ => {}
            }
        }
    }

    fn refresh(&mut self) {
        let mut children: Vec<PathBuf> = fs::read_dir(&self.current_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .filter(|path| !is_hidden(path))
            .collect();
        children.sort_by_key(|path| path.file_name().map(|n| n.to_ascii_lowercase()));

        self.has_parent = self.current_dir.parent().is_some();
        self.entries = self
            .current_dir
            .parent()
            .map(Path::to_path_buf)
            .into_iter()
            .chain(children)
            .collect();
        self.state.select((!self.entries.is_empty()).then_some(0));
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.entries.len();
        if let Some(current) = self.state.selected()
            && len > 0
        {
            let next = (current as isize + delta).rem_euclid(len as isize);
            self.state.select(Some(next as usize));
        }
    }

    fn open_selected(&mut self) {
        if let Some(path) = self.state.selected().and_then(|i| self.entries.get(i)) {
            self.current_dir = path.clone();
            self.refresh();
        }
    }

    fn go_up(&mut self) {
        if let Some(parent) = self.current_dir.parent() {
            self.current_dir = parent.to_path_buf();
            self.refresh();
        }
    }

    fn draw(&mut self, frame: &mut Frame) {
        let [title_area, path_area, list_area, help_area] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .areas(frame.area());

        let title = Paragraph::new(self.title.as_str()).block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Thick)
                .border_style(Style::default().fg(Color::Magenta))
                .title(Line::from(" Solo ").bold().fg(Color::Cyan)),
        );
        frame.render_widget(title, title_area);

        let path = Paragraph::new(format!("📂 {}", self.current_dir.display())).block(
            Block::default()
                .borders(Borders::ALL)
                .title(" Current folder "),
        );
        frame.render_widget(path, path_area);

        let items: Vec<ListItem> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, path)| {
                if i == 0 && self.has_parent {
                    ListItem::new(" ⬆️  ..")
                } else {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    ListItem::new(format!(" 📁 {name}"))
                }
            })
            .collect();
        let list = List::new(items)
            .block(Block::default().borders(Borders::ALL).title(" Folders "))
            .highlight_style(
                Style::default()
                    .bg(Color::Blue)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("» ");
        frame.render_stateful_widget(list, list_area, &mut self.state);

        let help = Paragraph::new(HELP)
            .alignment(Alignment::Center)
            .block(Block::default().borders(Borders::ALL));
        frame.render_widget(help, help_area);
    }
}

fn is_hidden(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
}

/// Puts the terminal into raw, alternate screen mode and restores it when dropped,
/// even if drawing fails part way through.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}
