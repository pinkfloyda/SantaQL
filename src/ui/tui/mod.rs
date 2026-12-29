mod app;
mod clipboard;
mod command;
mod completion;
mod editor;
mod output;
mod prompt_completion;
mod session;
mod tabs;
mod view;

use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        KeyboardEnhancementFlags, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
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

pub(super) fn is_data_path(path: &Path) -> bool {
    path.is_dir() || session::is_data_file(path)
}

pub(super) fn run(path: Option<PathBuf>) -> Result<()> {
    let mut app = App::new()?;
    if let Some(path) = path {
        app.load(path);
    }
    workspace(&mut app).map_err(|error| Error(error.to_string()))
}

fn workspace(app: &mut App) -> io::Result<()> {
    let mut stdout = io::stdout();
    enable_raw_mode()?;
    let mut restore = RestoreTerminal {
        keyboard_enhanced: false,
    };
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste
    )?;
    match execute!(
        stdout,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
    ) {
        Ok(()) => restore.keyboard_enhanced = true,
        Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
        Err(error) => return Err(error),
    }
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

struct RestoreTerminal {
    keyboard_enhanced: bool,
}

impl Drop for RestoreTerminal {
    fn drop(&mut self) {
        if self.keyboard_enhanced {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_paths_distinguish_data_from_query_files() {
        let sample =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/travel/hotels/quickstart");
        assert!(is_data_path(&sample.join("data")));
        assert!(is_data_path(&sample.join("data/Hotel.json")));
        assert!(is_data_path(&sample.join("data/Booking.csv")));
        assert!(!is_data_path(&sample.join("stays.santaql")));
        assert!(!is_data_path(&sample.join("data/Hotel.schema.json")));
    }
}
