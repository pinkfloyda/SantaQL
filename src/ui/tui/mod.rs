mod app;
mod command;
mod completion;
mod editor;
mod prompt_completion;
mod session;
mod tabs;
mod view;

use std::{
    io,
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use santaql::{Error, Result};

use self::{
    app::App,
    view::{Areas, View},
};

pub(super) fn run() -> Result<()> {
    let mut app = App::new()?;
    workspace(&mut app).map_err(|error| Error(error.to_string()))
}

fn workspace(app: &mut App) -> io::Result<()> {
    let mut stdout = io::stdout();
    enable_raw_mode()?;
    let _restore = RestoreTerminal;
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;
    let view = View::new();
    let mut areas = Areas::default();
    let mut redraw = true;
    let mut tick = Instant::now();
    while !app.quit {
        let changed = app.receive();
        if redraw || changed || (app.active() && tick.elapsed() >= Duration::from_millis(100)) {
            terminal.draw(|frame| areas = view.draw(frame, app))?;
            tick = Instant::now();
        }
        redraw = event::poll(Duration::from_millis(50))?;
        if redraw {
            app.event(event::read()?, &areas);
        }
    }
    Ok(())
}

struct RestoreTerminal;

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(
            io::stdout(),
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}
