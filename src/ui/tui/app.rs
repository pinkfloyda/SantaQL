use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, Sender, TryRecvError},
    time::Instant,
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Position;
use santaql::Result;

use super::{
    super::schema::{write_catalog, write_relation},
    command::{Command, HELP, Prompt},
    session::{self, Job, QueryResults, Sources, Update},
    tabs::Tabs,
    view::{Areas, TabAction},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Focus {
    Command,
    Editor,
    Output,
}

pub(super) enum Output {
    Welcome,
    Empty,
    Load(Text),
    Catalog(Text),
    Schema(Text),
    Help,
    History(Text),
    Results,
    Error(Text),
}

pub(super) struct Text {
    body: String,
    lines: Vec<usize>,
}

impl From<String> for Text {
    fn from(body: String) -> Self {
        let lines = std::iter::once(0)
            .chain(body.match_indices('\n').map(|(index, _)| index + 1))
            .collect();
        Self { body, lines }
    }
}

impl Text {
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn remaining(&self, offset: usize) -> &str {
        self.lines
            .get(offset)
            .map_or("", |&start| &self.body[start..])
    }
}

pub(super) struct Panel {
    pub output: Output,
    pub last_results: Option<Text>,
    pub last_run: String,
    pub scroll: (usize, u16),
    status: String,
}

impl Panel {
    fn new(output: Output) -> Self {
        Self {
            output,
            last_results: None,
            last_run: String::new(),
            scroll: (0, 0),
            status: String::new(),
        }
    }

    pub fn draft() -> Self {
        Self::new(Output::Results)
    }

    fn show(&mut self, output: Output) {
        self.scroll = (0, 0);
        self.output = output;
    }

    fn error(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.status = message.lines().next().unwrap_or("Error").into();
        self.show(Output::Error(message.into()));
    }

    fn results(&mut self, result: Result<QueryResults>) {
        match result {
            Ok(QueryResults {
                json,
                rows,
                elapsed,
            }) => {
                let noun = if rows == 1 { "row" } else { "rows" };
                self.last_run = format!("{rows} {noun} · {:.2}s", elapsed.as_secs_f64());
                self.status = format!("{} · Shift+Tab to view", self.last_run);
                self.last_results = Some(json.into());
                self.show(Output::Results);
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    fn scroll(&mut self, code: KeyCode, height: u16) {
        let (row, col) = self.scroll;
        let last = self.lines().saturating_sub(usize::from(height.max(1)));
        self.scroll = match code {
            KeyCode::Up | KeyCode::Char('k') => (row.saturating_sub(1), col),
            KeyCode::Down | KeyCode::Char('j') => (row.saturating_add(1).min(last), col),
            KeyCode::Left | KeyCode::Char('h') => (row, col.saturating_sub(1)),
            KeyCode::Right | KeyCode::Char('l') => (row, col.saturating_add(1)),
            KeyCode::Home => (0, 0),
            KeyCode::End => (last, col),
            _ => self.scroll,
        };
    }

    pub fn lines(&self) -> usize {
        match &self.output {
            Output::Load(text)
            | Output::Catalog(text)
            | Output::Schema(text)
            | Output::History(text) => text.len(),
            Output::Error(text) => {
                text.len() + self.last_results.as_ref().map_or(0, |rows| rows.len() + 2)
            }
            Output::Welcome | Output::Empty => 1,
            Output::Help => HELP.lines().count(),
            Output::Results => self.last_results.as_ref().map_or(1, Text::len),
        }
    }
}

struct Busy {
    started: Instant,
    label: String,
    tab_id: Option<usize>,
}

pub(super) struct App {
    pub tabs: Tabs,
    pub focus: Focus,
    pub prompt: Prompt,
    pub sources: Sources,
    pub quit: bool,
    welcome: Panel,
    busy: Option<Busy>,
    jobs: Sender<Job>,
    responses: Receiver<Update>,
    disconnected: bool,
}

impl App {
    pub fn new() -> Result<Self> {
        let (jobs, responses) = session::start()?;
        Ok(Self {
            tabs: Tabs::default(),
            focus: Focus::Command,
            prompt: Prompt::default(),
            sources: Sources::default(),
            quit: false,
            welcome: Panel::new(Output::Welcome),
            busy: None,
            jobs,
            responses,
            disconnected: false,
        })
    }

    pub fn editing(&self) -> bool {
        self.tabs.current().is_some()
    }

    pub fn draft_is_normal(&self) -> bool {
        self.focus == Focus::Editor
            && self
                .tabs
                .current()
                .is_some_and(|tab| tab.editor.state.mode == edtui::EditorMode::Normal)
    }

    pub fn panel(&self) -> &Panel {
        self.tabs.current().map_or(&self.welcome, |tab| &tab.panel)
    }

    fn panel_mut(&mut self) -> &mut Panel {
        self.tabs
            .current_mut()
            .map_or(&mut self.welcome, |tab| &mut tab.panel)
    }

    fn destination(&mut self, id: Option<usize>) -> Option<&mut Panel> {
        match id {
            None => Some(&mut self.welcome),
            Some(id) => self
                .tabs
                .items
                .iter_mut()
                .find(|tab| tab.id == id)
                .map(|tab| &mut tab.panel),
        }
    }

    pub fn status(&self) -> String {
        match &self.busy {
            Some(busy) => format!(
                "{} · {:.1}s",
                busy.label,
                busy.started.elapsed().as_secs_f64()
            ),
            None => self.panel().status.clone(),
        }
    }

    pub fn active(&self) -> bool {
        self.busy.is_some()
    }

    pub fn receive(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.responses.try_recv() {
                Ok(update) => {
                    changed = true;
                    self.update(update);
                }
                Err(TryRecvError::Disconnected) if !self.disconnected => {
                    self.disconnected = true;
                    self.busy = None;
                    self.panel_mut().error("The session worker stopped.");
                    return true;
                }
                Err(_) => return changed,
            }
        }
    }

    fn update(&mut self, update: Update) {
        match update {
            Update::Scanning(path) => {
                if let Some(busy) = &mut self.busy {
                    busy.label = format!("Scanning {}", path.display());
                }
            }
            Update::Loaded(sources, report) => {
                self.sources = sources;
                let destination = self.busy.take().and_then(|busy| busy.tab_id);
                self.refresh_editor();
                let status = self.table_count();
                let panel = if let Some(panel) = self.destination(destination) {
                    panel
                } else {
                    self.panel_mut()
                };
                panel.status = status;
                panel.show(Output::Load(report.into()));
            }
            Update::Results(result) => {
                if let Some(busy) = self.busy.take()
                    && let Some(panel) = self.destination(busy.tab_id)
                {
                    panel.results(result);
                }
            }
        }
    }

    pub fn table_count(&self) -> String {
        let count = self.sources.paths.len();
        let noun = if count == 1 { "table" } else { "tables" };
        format!("{count} {noun}")
    }

    pub fn event(&mut self, event: Event, areas: &Areas) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key, areas),
            Event::Mouse(mouse) => self.mouse(mouse, areas),
            Event::Paste(text) => match self.focus {
                Focus::Command => self.prompt.paste(&text),
                Focus::Editor => {
                    if let Some(tab) = self.tabs.current_mut() {
                        tab.editor.paste(&text);
                    }
                }
                Focus::Output => {}
            },
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent, areas: &Areas) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let normal_draft = self.draft_is_normal();
        if self.editing()
            && let Some(action) = tab_shortcut(key)
        {
            self.tab_action(action);
            if normal_draft && let Some(tab) = self.tabs.current_mut() {
                tab.editor.enter_normal();
            }
            return;
        }
        match key.code {
            KeyCode::Char('c') if ctrl => self.close_current(),
            KeyCode::Char('l') if ctrl => self.clear(),
            KeyCode::Char('r') if ctrl => self.run_draft(),
            KeyCode::Char('t') if ctrl => self.tab_action(TabAction::New),
            KeyCode::F(5) if self.editing() => self.run_draft(),
            KeyCode::BackTab | KeyCode::F(6) => self.cycle_focus(),
            KeyCode::Tab if key.modifiers == KeyModifiers::SHIFT => self.cycle_focus(),
            KeyCode::F(7) => self.tab_action(TabAction::Previous),
            KeyCode::F(8) => self.tab_action(TabAction::Next),
            KeyCode::F(9) => self.close_current(),
            KeyCode::Char(':')
                if normal_draft
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                self.set_focus(Focus::Command);
            }
            _ => match self.focus {
                Focus::Command if key.code == KeyCode::Enter => {
                    if !self.prompt.accept_completion() {
                        self.command();
                    }
                }
                Focus::Command if key.code == KeyCode::Tab && key.modifiers.is_empty() => {
                    self.prompt.complete(&self.sources.schemas);
                }
                Focus::Command
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    self.prompt.key(key.code);
                }
                Focus::Editor => {
                    if let Some(tab) = self.tabs.current_mut() {
                        tab.editor.key(key, &self.sources.schemas);
                    }
                }
                Focus::Output => self
                    .panel_mut()
                    .scroll(key.code, areas.output.height.saturating_sub(2)),
                Focus::Command => {}
            },
        }
    }

    fn cycle_focus(&mut self) {
        let next = match self.focus {
            Focus::Command if self.editing() => Focus::Editor,
            Focus::Editor | Focus::Command => Focus::Output,
            Focus::Output => Focus::Command,
        };
        self.set_focus(next);
    }

    fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
        if focus != Focus::Command {
            self.prompt.dismiss_popup();
        }
        if focus != Focus::Editor
            && let Some(tab) = self.tabs.current_mut()
        {
            tab.editor.completion = None;
        }
    }

    fn mouse(&mut self, mouse: MouseEvent, areas: &Areas) {
        let point = Position::new(mouse.column, mouse.row);
        let left_click = mouse.kind == MouseEventKind::Down(MouseButton::Left);
        if left_click && let Some(action) = areas.tab_action(point) {
            self.tab_action(action);
            return;
        }
        if left_click && areas.query_button.contains(point) {
            if self.editing() {
                self.run_draft();
            } else {
                self.open_editor();
            }
            return;
        }
        if left_click
            && areas.draft_hint_button.contains(point)
            && let Some(tab) = self.tabs.current_mut()
        {
            tab.show_draft_hint = !tab.show_draft_hint;
            return;
        }
        if areas.draft_hint.contains(point) {
            if let Some(tab) = self.tabs.current_mut() {
                let limit = areas.draft_hint_scroll_limit();
                let offset = tab.draft_hint_offset.min(limit);
                tab.draft_hint_offset = match mouse.kind {
                    MouseEventKind::ScrollUp => offset.saturating_sub(1),
                    MouseEventKind::ScrollDown => offset.saturating_add(1).min(limit),
                    _ => offset,
                };
            }
            return;
        }
        if left_click && areas.command.contains(point) {
            self.set_focus(Focus::Command);
            return;
        }
        if areas.output.contains(point) {
            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => self.set_focus(Focus::Output),
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                    let direction = if mouse.kind == MouseEventKind::ScrollUp {
                        KeyCode::Up
                    } else {
                        KeyCode::Down
                    };
                    for _ in 0..3 {
                        self.panel_mut()
                            .scroll(direction, areas.output.height.saturating_sub(2));
                    }
                }
                _ => {}
            }
        } else if areas.editor.contains(point) {
            if left_click {
                self.set_focus(Focus::Editor);
            }
            if self.focus == Focus::Editor
                && let Some(tab) = self.tabs.current_mut()
            {
                tab.editor.mouse(mouse);
            }
        }
    }

    fn command(&mut self) {
        let input = self.prompt.submit();
        if !input.trim().is_empty() {
            self.panel_mut().status.clear();
        }
        let output = match Command::parse(&input) {
            Ok(Some(Command::Load(path))) => return self.load(path),
            Ok(Some(Command::Catalog)) => {
                let catalog = self
                    .sources
                    .paths
                    .iter()
                    .map(|(name, path)| format!("{name} ({})", path.display()))
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = if catalog.is_empty() {
                    "No tables loaded.".into()
                } else {
                    catalog
                };
                Output::Catalog(text.into())
            }
            Ok(Some(Command::Schema(name))) => match self.schema(name) {
                Ok(output) => output,
                Err(error) => return self.panel_mut().error(error.to_string()),
            },
            Ok(Some(Command::Query)) => return self.open_editor(),
            Ok(Some(Command::New)) => return self.tab_action(TabAction::New),
            Ok(Some(Command::Close)) => return self.close_current(),
            Ok(Some(Command::Tab(id))) => return self.tab_action(TabAction::Select(id)),
            Ok(Some(Command::Clear)) => return self.clear(),
            Ok(Some(Command::History)) => Output::History(self.prompt.entries.join("\n").into()),
            Ok(Some(Command::Help)) => Output::Help,
            Ok(Some(Command::Quit)) => {
                self.quit = true;
                return;
            }
            Ok(None) => return,
            Err(message) => return self.panel_mut().error(message),
        };
        self.panel_mut().show(output);
    }

    fn schema(&self, name: Option<&str>) -> Result<Output> {
        let mut bytes = Vec::new();
        let catalog = &self.sources.schemas;
        if let Some(name) = name {
            let fields = catalog
                .get(name)
                .ok_or_else(|| santaql::Error(format!("Unknown relation {name:?}.")))?;
            write_relation(&mut bytes, name, fields)
        } else {
            write_catalog(&mut bytes, catalog)
        }
        .map_err(|error| santaql::Error(error.to_string()))?;
        let text = if bytes.is_empty() {
            "No tables loaded.".into()
        } else {
            String::from_utf8_lossy(&bytes).into_owned()
        };
        Ok(Output::Schema(text.into()))
    }

    fn clear(&mut self) {
        self.prompt.dismiss_popup();
        let panel = self.panel_mut();
        panel.status.clear();
        panel.show(Output::Empty);
    }

    fn tab_action(&mut self, action: TabAction) {
        match action {
            TabAction::New => self.tabs.open(),
            TabAction::Select(id) => {
                if !self.tabs.select(id) {
                    self.panel_mut().error(format!("No query tab {id}."));
                    return;
                }
            }
            TabAction::Previous | TabAction::Next => {
                if !self.tabs.step(matches!(action, TabAction::Next)) {
                    return;
                }
            }
            TabAction::Close(id) => {
                let was_current = self.tabs.current().is_some_and(|tab| tab.id == id);
                if !self.tabs.close(id) || !was_current {
                    return;
                }
                if !self.editing() {
                    self.set_focus(Focus::Command);
                } else {
                    self.refresh_editor();
                }
                return;
            }
        }
        self.set_focus(Focus::Editor);
        self.refresh_editor();
    }

    fn close_current(&mut self) {
        if let Some(tab) = self.tabs.current() {
            self.tab_action(TabAction::Close(tab.id));
        }
    }

    fn open_editor(&mut self) {
        if !self.editing() {
            self.tabs.open();
        }
        self.set_focus(Focus::Editor);
        self.refresh_editor();
        let panel = self.panel_mut();
        panel.show(Output::Results);
        panel.status.clear();
    }

    fn refresh_editor(&mut self) {
        if self.focus == Focus::Editor
            && let Some(tab) = self.tabs.current_mut()
        {
            tab.editor.open(&self.sources.schemas);
        }
    }

    fn run_draft(&mut self) {
        let Some(tab) = self.tabs.current_mut() else {
            return;
        };
        let draft = tab.editor.text();
        tab.editor.completion = None;
        if draft.trim().is_empty() {
            tab.panel.error("Enter a SantaQL query first.");
        } else {
            let status = format!("Running Query {}", tab.id);
            self.submit(Job::Query(draft), status);
        }
    }

    pub fn load(&mut self, path: PathBuf) {
        let label = format!("Loading {}", path.display());
        self.submit(Job::Load(path), label);
    }

    fn submit(&mut self, job: Job, label: String) {
        if self.busy.is_some() {
            return;
        }
        match self.jobs.send(job) {
            Ok(()) => {
                self.busy = Some(Busy {
                    started: Instant::now(),
                    label,
                    tab_id: self.tabs.current().map(|tab| tab.id),
                })
            }
            Err(_) => self.panel_mut().error("The session worker stopped."),
        }
    }
}

fn tab_shortcut(key: KeyEvent) -> Option<TabAction> {
    if key.modifiers != KeyModifiers::CONTROL {
        return None;
    }
    match key.code {
        KeyCode::Char('p') => Some(TabAction::Previous),
        // Crossterm also reports the legacy Ctrl+] byte as Ctrl+5.
        KeyCode::Char('n' | ']' | '5') => Some(TabAction::Next),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(tab_id: usize) -> Busy {
        Busy {
            started: Instant::now(),
            label: "Running query".into(),
            tab_id: Some(tab_id),
        }
    }

    #[test]
    fn control_p_and_n_switch_tabs_and_angle_shortcuts_are_inactive() {
        let mut app = App::new().unwrap();
        app.open_editor();
        let areas = Areas::default();
        let press = |app: &mut App, code| {
            app.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), &areas);
        };
        let control = |app: &mut App, ch| {
            app.event(
                Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)),
                &areas,
            );
        };

        for ch in ['<', '+', '>'] {
            press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.tabs.items.len(), 1);
        assert_eq!(app.tabs.current().unwrap().editor.text(), "<+>");

        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('+'));
        assert_eq!(app.tabs.items.len(), 1);
        control(&mut app, 't');
        assert_eq!(app.tabs.current().unwrap().id, 2);
        press(&mut app, KeyCode::F(7));
        press(&mut app, KeyCode::Char('i'));
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Esc);

        press(&mut app, KeyCode::Char('<'));
        control(&mut app, '<');
        assert_eq!(app.tabs.current().unwrap().id, 2);
        control(&mut app, 'p');
        assert!(app.draft_is_normal());
        assert_eq!(app.tabs.current().unwrap().id, 1);
        assert_eq!(app.tabs.current().unwrap().editor.text(), "<+>");
        control(&mut app, '>');
        assert_eq!(app.tabs.current().unwrap().id, 1);
        control(&mut app, 'n');
        assert_eq!(app.tabs.current().unwrap().id, 2);
        control(&mut app, 'n');
        assert_eq!(app.tabs.current().unwrap().id, 1);
        control(&mut app, 'p');
        assert_eq!(app.tabs.current().unwrap().id, 2);
        control(&mut app, '5');
        assert_eq!(app.tabs.current().unwrap().id, 1);
    }

    #[test]
    fn shift_tab_cycles_focus_and_ctrl_c_closes_the_tab() {
        let mut app = App::new().unwrap();
        let areas = Areas::default();
        let close = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        app.event(Event::Key(close), &areas);
        assert!(!app.quit);

        app.open_editor();
        let shift_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        app.event(Event::Key(shift_tab), &areas);
        assert!(app.focus == Focus::Output);
        app.event(Event::Key(shift_tab), &areas);
        assert!(app.focus == Focus::Command);
        app.event(
            Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT)),
            &areas,
        );
        assert!(app.focus == Focus::Editor);

        app.event(Event::Key(close), &areas);
        assert!(!app.editing());
        assert!(!app.quit);
        assert!(app.focus == Focus::Command);
    }

    #[test]
    fn a_query_finishes_in_its_own_tab_after_a_switch_and_is_ignored_after_close() {
        let mut app = App::new().unwrap();
        app.tab_action(TabAction::New);
        app.busy = Some(running(1));
        app.tab_action(TabAction::New);
        app.update(Update::Results(Ok(QueryResults {
            json: "[42]".into(),
            rows: 1,
            elapsed: Default::default(),
        })));
        assert!(app.panel().last_results.is_none());
        app.tab_action(TabAction::Select(1));
        assert_eq!(
            app.panel().last_results.as_ref().unwrap().remaining(0),
            "[42]"
        );

        app.busy = Some(running(1));
        app.close_current();
        app.tab_action(TabAction::New);
        app.update(Update::Results(Err(santaql::Error(
            "Closed tab's error".into(),
        ))));
        assert!(matches!(app.panel().output, Output::Results));
        assert_eq!(app.tabs.current().unwrap().id, 3);
    }
}
