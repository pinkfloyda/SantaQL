use std::{
    ops::Range,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, TryRecvError},
    },
    time::Instant,
};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use santaql::Result;

use super::{
    super::schema::{write_catalog, write_relation},
    clipboard,
    command::{Command, HELP, Prompt},
    output::Wrapped,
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
    Load(String),
    Catalog(String),
    Schema(String),
    Help,
    History(String),
    Results,
    Error(String),
}

pub(super) struct Panel {
    pub output: Output,
    pub last_results: Option<String>,
    pub last_run: String,
    pub scroll: usize,
    pub wrapped: Wrapped,
    pub selection: Range<usize>,
    selection_anchor: Option<Range<usize>>,
    dragging: bool,
    pub previous_start: Option<usize>,
    status: String,
}

impl Panel {
    fn new(output: Output) -> Self {
        Self {
            output,
            last_results: None,
            last_run: String::new(),
            scroll: 0,
            wrapped: Wrapped::default(),
            selection: 0..0,
            selection_anchor: None,
            dragging: false,
            previous_start: None,
            status: String::new(),
        }
    }

    pub fn draft() -> Self {
        Self::new(Output::Results)
    }

    fn show(&mut self, output: Output) {
        self.scroll = 0;
        self.wrapped = Wrapped::default();
        self.selection = 0..0;
        self.selection_anchor = None;
        self.dragging = false;
        self.previous_start = None;
        self.output = output;
    }

    fn error(&mut self, message: impl Into<String>) {
        let mut message = message.into();
        self.status = message.lines().next().unwrap_or("Error").into();
        let previous_start = self.last_results.as_ref().map(|previous| {
            message.push_str("\n\n");
            let start = message.len();
            message.push_str(&format!("Last results · {}\n{previous}", self.last_run));
            start
        });
        self.show(Output::Error(message));
        self.previous_start = previous_start;
    }

    fn results(&mut self, result: Result<QueryResults>) {
        match result {
            Ok(QueryResults {
                changed,
                json,
                rows,
                elapsed,
            }) => {
                let noun = if rows == 1 { "row" } else { "rows" };
                self.last_run = format!("{rows} {noun} · {:.2}s", elapsed.as_secs_f64());
                self.status = if changed.is_empty() {
                    format!("{} · Shift+Tab to view", self.last_run)
                } else {
                    format!(
                        "{} · {} changed on disk. Load again to refresh columns",
                        self.last_run,
                        changed.join(", ")
                    )
                };
                self.last_results = Some(json);
                self.show(Output::Results);
            }
            Err(error) => self.error(error.to_string()),
        }
    }

    fn scroll(&mut self, code: KeyCode, height: u16) {
        let last = self
            .wrapped
            .rows
            .len()
            .saturating_sub(usize::from(height.max(1)));
        self.scroll = match code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll.saturating_add(1).min(last),
            KeyCode::PageUp => self.scroll.saturating_sub(usize::from(height)),
            KeyCode::PageDown => self.scroll.saturating_add(usize::from(height)).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Esc => {
                self.selection = 0..0;
                self.selection_anchor = None;
                self.dragging = false;
                self.scroll
            }
            _ => self.scroll,
        };
    }

    pub fn prepare(&mut self, inner: Rect) {
        if self.wrapped.width != inner.width {
            self.wrapped = Wrapped::new(self.text(), inner.width);
        }
        self.scroll = self.scroll.min(
            self.wrapped
                .rows
                .len()
                .saturating_sub(usize::from(inner.height.max(1))),
        );
    }

    pub fn text(&self) -> &str {
        match &self.output {
            Output::Load(text)
            | Output::Catalog(text)
            | Output::Schema(text)
            | Output::History(text)
            | Output::Error(text) => text,
            Output::Welcome => "Load a file or directory to start.",
            Output::Empty => "",
            Output::Help => HELP,
            Output::Results => self
                .last_results
                .as_deref()
                .unwrap_or("Click Query or press Ctrl+R to run the draft."),
        }
    }

    fn hit(&self, point: Position, inner: Rect) -> Range<usize> {
        self.wrapped.hit(
            self.text(),
            self.scroll + usize::from(point.y.clamp(inner.top(), inner.bottom() - 1) - inner.top()),
            usize::from(point.x.clamp(inner.left(), inner.right() - 1) - inner.left()),
        )
    }

    fn select(&mut self, mouse: MouseEvent, inner: Rect) {
        let shift = mouse.modifiers.contains(KeyModifiers::SHIFT);
        let point = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.dragging = true;
                if !shift || self.selection_anchor.is_none() {
                    self.selection = 0..0;
                    self.selection_anchor = Some(self.hit(point, inner));
                    return;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.dragging => {}
            MouseEventKind::Up(MouseButton::Left) if self.dragging => self.dragging = false,
            _ => return,
        }
        if let Some(anchor) = &self.selection_anchor {
            let hit = self.hit(point, inner);
            if shift || hit != *anchor || !self.selection.is_empty() {
                self.selection = anchor.start.min(hit.start)..anchor.end.max(hit.end);
            }
        }
    }

    fn select_all(&mut self) {
        self.selection = 0..self.text().len();
        self.selection_anchor = Some(0..0);
        self.dragging = false;
    }

    fn selected_text(&self) -> Option<&str> {
        (!self.selection.is_empty()).then(|| &self.text()[self.selection.clone()])
    }
}

struct Busy {
    started: Instant,
    label: String,
    tab_id: Option<usize>,
    cancel: Option<Arc<AtomicBool>>,
}

impl Busy {
    fn cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
    }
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
    interrupt: Arc<duckdb::InterruptHandle>,
    disconnected: bool,
    /// A tab and its unsaved draft after one request to close it.
    closing: Option<(usize, String)>,
}

impl App {
    pub fn new() -> Result<Self> {
        let (jobs, responses, interrupt) = session::start()?;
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
            interrupt,
            disconnected: false,
            closing: None,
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

    pub(super) fn panel_mut(&mut self) -> &mut Panel {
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
                Err(_) => {
                    // An interrupt immediately before DuckDB starts may be
                    // cleared by startup. Retry until the worker acknowledges.
                    // No new job can start while this cancellation is pending.
                    if self.busy.as_ref().is_some_and(Busy::cancelled) {
                        self.interrupt.interrupt();
                    }
                    return changed;
                }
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
                panel.show(Output::Load(report));
            }
            Update::Results(result) => {
                if let Some(busy) = self.busy.take()
                    && let Some(panel) = self.destination(busy.tab_id)
                {
                    if busy.cancelled() {
                        panel.status = "Query cancelled.".into();
                    } else {
                        panel.results(result);
                    }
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
            Event::Paste(text) => self.paste(&text),
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent, areas: &Areas) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let clipboard_key = matches!(key.modifiers, KeyModifiers::CONTROL | KeyModifiers::SUPER);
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
            KeyCode::Char('a') if clipboard_key => match self.focus {
                Focus::Editor => {
                    if let Some(tab) = self.tabs.current_mut() {
                        tab.editor.select_all();
                    }
                }
                Focus::Output => self.panel_mut().select_all(),
                Focus::Command => {}
            },
            KeyCode::Char('c' | 'C')
                if (clipboard_key
                    || key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::SHIFT))
                    && self.focus != Focus::Command =>
            {
                self.copy(self.focus);
            }
            KeyCode::Char('v') if clipboard_key && self.focus != Focus::Output => {
                match clipboard::paste() {
                    Ok(text) => self.paste(&text),
                    Err(error) => self.panel_mut().status = format!("Could not paste: {error}"),
                }
            }
            KeyCode::Char('d') if key.modifiers == KeyModifiers::CONTROL => self.close_current(),
            KeyCode::Char('g') if key.modifiers == KeyModifiers::CONTROL => {
                if let Some(busy) = &mut self.busy
                    && let Some(flag) = &busy.cancel
                {
                    flag.store(true, Ordering::Relaxed);
                    busy.label = "Cancelling query".into();
                    self.interrupt.interrupt();
                }
            }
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
                    && !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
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
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) =>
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
        if focus != Focus::Output {
            self.panel_mut().dragging = false;
        }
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
        if mouse.kind == MouseEventKind::Down(MouseButton::Right) {
            if areas.editor.contains(point) {
                self.copy(Focus::Editor);
                return;
            }
            if areas.output.contains(point) {
                self.copy(Focus::Output);
                return;
            }
        }
        let inner = areas.output_inner();
        if !inner.is_empty()
            && self.panel().dragging
            && matches!(
                mouse.kind,
                MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
            )
        {
            self.panel_mut().select(mouse, inner);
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
                MouseEventKind::Down(MouseButton::Left) => {
                    self.set_focus(Focus::Output);
                    if inner.contains(point) {
                        self.panel_mut().select(mouse, inner);
                    }
                }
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
                && matches!(
                    mouse.kind,
                    MouseEventKind::Down(MouseButton::Left)
                        | MouseEventKind::Up(MouseButton::Left)
                        | MouseEventKind::Drag(MouseButton::Left)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown
                )
                && let Some(tab) = self.tabs.current_mut()
            {
                tab.editor.mouse(mouse);
            }
        }
    }

    fn copy(&mut self, focus: Focus) {
        let text = match focus {
            Focus::Editor => self
                .tabs
                .current()
                .and_then(|tab| tab.editor.selected_text()),
            Focus::Output => self.panel().selected_text().map(str::to_owned),
            Focus::Command => None,
        };
        self.panel_mut().status = match text {
            Some(text) if !text.is_empty() => match clipboard::copy(&text) {
                Ok(message) => message.into(),
                Err(error) => format!("Could not copy text: {error}"),
            },
            _ => "Select text to copy".into(),
        };
    }

    fn paste(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.focus {
            Focus::Command => self.prompt.paste(text),
            Focus::Editor => {
                if let Some(tab) = self.tabs.current_mut() {
                    tab.editor.paste(text);
                }
            }
            Focus::Output => {}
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
                Output::Catalog(text)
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
            Ok(Some(Command::History)) => Output::History(self.prompt.entries.join("\n")),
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
        Ok(Output::Schema(text))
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
                if !self.confirm_close(id) {
                    return;
                }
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

    /// Nothing saves a draft, so ask once more before discarding its text.
    fn confirm_close(&mut self, id: usize) -> bool {
        let draft = self.tabs.items.iter().find(|tab| tab.id == id);
        let request = (id, draft.map_or_else(String::new, |tab| tab.editor.text()));
        if request.1.trim().is_empty() || self.closing.as_ref() == Some(&request) {
            self.closing = None;
            return true;
        }
        self.closing = Some(request);
        self.panel_mut().status =
            format!("Query {id} has an unsaved draft. Close it again to discard the text");
        false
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
            let status = format!("Running Query {} · Ctrl+G to cancel", tab.id);
            self.submit(Job::Query(draft, Arc::default()), status);
        }
    }

    pub fn load(&mut self, path: PathBuf) {
        let label = format!("Loading {}", path.display());
        self.submit(Job::Load(path), label);
    }

    fn submit(&mut self, job: Job, label: String) {
        self.closing = None;
        if self.busy.is_some() {
            return;
        }
        let cancel = match &job {
            Job::Query(_, flag) => Some(Arc::clone(flag)),
            Job::Load(_) => None,
        };
        match self.jobs.send(job) {
            Ok(()) => {
                self.busy = Some(Busy {
                    started: Instant::now(),
                    label,
                    tab_id: self.tabs.current().map(|tab| tab.id),
                    cancel,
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

    fn left_mouse(
        kind: MouseEventKind,
        column: u16,
        row: u16,
        modifiers: KeyModifiers,
    ) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers,
        }
    }

    #[test]
    fn output_mouse_selection_copies_unwrapped_text_and_can_scroll_past_a_wrap() {
        let mut panel = Panel::new(Output::History("hello world\nnext".into()));
        let area = Rect::new(10, 4, 6, 2);
        panel.prepare(area);
        let left = MouseButton::Left;
        panel.select(
            left_mouse(MouseEventKind::Down(left), 12, 4, KeyModifiers::NONE),
            area,
        );
        panel.select(
            left_mouse(MouseEventKind::Drag(left), 12, 5, KeyModifiers::NONE),
            area,
        );
        panel.select(
            left_mouse(MouseEventKind::Up(left), 12, 5, KeyModifiers::NONE),
            area,
        );
        assert_eq!(panel.selected_text(), Some("llo wor"));
        panel.scroll(KeyCode::End, area.height);
        assert_eq!(panel.scroll, 1);
        panel.prepare(Rect::new(10, 4, 12, 2));
        assert_eq!(panel.scroll, 0);
        assert_eq!(panel.selected_text(), Some("llo wor"));
        panel.select_all();
        assert_eq!(panel.selected_text(), Some("hello world\nnext"));
    }

    #[test]
    fn output_shift_click_extends_from_the_original_click_across_wrapping_and_scroll() {
        let mut panel = Panel::new(Output::History("hello world\nnext".into()));
        let area = Rect::new(10, 4, 6, 2);
        let left = MouseButton::Left;
        panel.prepare(area);
        panel.select(
            left_mouse(MouseEventKind::Down(left), 12, 4, KeyModifiers::NONE),
            area,
        );
        panel.select(
            left_mouse(MouseEventKind::Up(left), 12, 4, KeyModifiers::NONE),
            area,
        );
        assert_eq!(panel.selected_text(), None);

        panel.scroll(KeyCode::End, area.height);
        panel.select(
            left_mouse(MouseEventKind::Down(left), 11, 5, KeyModifiers::SHIFT),
            area,
        );
        panel.select(
            left_mouse(MouseEventKind::Up(left), 11, 5, KeyModifiers::SHIFT),
            area,
        );
        assert_eq!(panel.selected_text(), Some("llo world\nne"));
        panel.select(
            left_mouse(MouseEventKind::Down(left), 12, 4, KeyModifiers::SHIFT),
            area,
        );
        assert_eq!(panel.selected_text(), Some("llo wor"));
    }

    #[test]
    fn control_and_command_a_select_the_whole_focused_pane() {
        let mut app = App::new().unwrap();
        app.open_editor();
        let areas = Areas::default();
        let draft = "Hotel {\n    name,\n}\n";
        app.event(Event::Paste(draft.into()), &areas);
        let select = |app: &mut App, modifier| {
            app.event(
                Event::Key(KeyEvent::new(KeyCode::Char('a'), modifier)),
                &areas,
            );
        };

        select(&mut app, KeyModifiers::SUPER);
        let editor = &app.tabs.current().unwrap().editor;
        assert_eq!(editor.state.mode, edtui::EditorMode::Visual);
        assert_eq!(editor.selected_text().as_deref(), Some(draft));
        assert_eq!(app.panel().selected_text(), None);

        app.set_focus(Focus::Output);
        app.panel_mut()
            .show(Output::History("hello world\nnext".into()));
        app.panel_mut().prepare(Rect::new(0, 0, 5, 1));
        app.panel_mut().scroll(KeyCode::End, 1);
        select(&mut app, KeyModifiers::CONTROL);
        assert_eq!(app.panel().selected_text(), Some("hello world\nnext"));
    }

    fn running(tab_id: usize) -> Busy {
        Busy {
            started: Instant::now(),
            label: "Running query".into(),
            tab_id: Some(tab_id),
            cancel: Some(Arc::default()),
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
    fn shift_tab_cycles_focus_and_ctrl_d_closes_the_tab() {
        let mut app = App::new().unwrap();
        let areas = Areas::default();
        let close = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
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

        app.event(
            Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            &areas,
        );
        assert!(app.editing());
        assert_eq!(app.status(), "Select text to copy");
        app.event(Event::Key(close), &areas);
        assert!(!app.editing());
        assert!(!app.quit);
        assert!(app.focus == Focus::Command);
    }

    #[test]
    fn closing_a_tab_with_text_needs_a_second_request() {
        let mut app = App::new().unwrap();
        let areas = Areas::default();
        let close = Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        app.open_editor();
        app.event(Event::Paste("Hotel".into()), &areas);
        app.event(close.clone(), &areas);
        assert!(app.editing() && app.status().contains("unsaved draft"));
        // An edit after the warning asks again.
        app.event(Event::Paste(" { id }".into()), &areas);
        app.event(close.clone(), &areas);
        assert!(app.editing());
        app.event(close.clone(), &areas);
        assert!(!app.editing());
        // An empty draft closes at once.
        app.open_editor();
        app.event(close, &areas);
        assert!(!app.editing());
    }

    #[test]
    fn terminal_paste_replaces_a_selected_draft_and_leaves_output_read_only() {
        let mut app = App::new().unwrap();
        let areas = Areas::default();
        app.open_editor();
        app.event(Event::Paste("Hotel {\n    name,\n}\n".into()), &areas);
        app.event(
            Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL)),
            &areas,
        );
        app.event(Event::Paste("Hotel { id }\r\n".into()), &areas);
        assert_eq!(app.tabs.current().unwrap().editor.text(), "Hotel { id }\n");

        app.set_focus(Focus::Output);
        app.event(Event::Paste("ignored".into()), &areas);
        assert_eq!(app.tabs.current().unwrap().editor.text(), "Hotel { id }\n");
        app.set_focus(Focus::Command);
        app.event(Event::Paste("catalog".into()), &areas);
        assert_eq!(app.prompt.text(), "catalog");
    }

    #[test]
    fn quit_is_explicit_and_ctrl_z_does_not_exit() {
        let mut app = App::new().unwrap();
        app.open_editor();
        let ctrl_z = Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));

        for focus in [Focus::Command, Focus::Editor, Focus::Output] {
            app.set_focus(focus);
            app.event(ctrl_z.clone(), &Areas::default());
            assert!(!app.quit);
        }
        app.set_focus(Focus::Command);
        app.event(Event::Paste("quit".into()), &Areas::default());
        app.event(
            Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            &Areas::default(),
        );
        assert!(app.quit);
    }

    #[test]
    fn a_query_finishes_in_its_own_tab_after_a_switch_and_is_ignored_after_close() {
        let mut app = App::new().unwrap();
        app.tab_action(TabAction::New);
        app.busy = Some(running(1));
        app.tab_action(TabAction::New);
        app.update(Update::Results(Ok(QueryResults {
            changed: Vec::new(),
            json: "[42]".into(),
            rows: 1,
            elapsed: Default::default(),
        })));
        assert!(app.panel().last_results.is_none());
        app.tab_action(TabAction::Select(1));
        assert_eq!(app.panel().last_results.as_deref().unwrap(), "[42]");

        app.busy = Some(running(1));
        app.close_current();
        app.tab_action(TabAction::New);
        app.update(Update::Results(Err(santaql::Error(
            "Closed tab's error".into(),
        ))));
        assert!(matches!(app.panel().output, Output::Results));
        assert_eq!(app.tabs.current().unwrap().id, 3);
    }

    #[test]
    fn cancelling_discards_a_completion_already_queued_for_another_tab() {
        let mut app = App::new().unwrap();
        app.tab_action(TabAction::New);
        app.panel_mut().last_results = Some("[1]".into());
        app.busy = Some(running(1));
        app.tab_action(TabAction::New);
        app.event(
            Event::Key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL)),
            &Areas::default(),
        );
        assert!(app.active());
        app.update(Update::Results(Ok(QueryResults {
            changed: Vec::new(),
            json: "[42]".into(),
            rows: 1,
            elapsed: Default::default(),
        })));
        assert!(app.panel().last_results.is_none());
        app.tab_action(TabAction::Select(1));
        assert_eq!(app.panel().last_results.as_deref(), Some("[1]"));
        assert_eq!(app.status(), "Query cancelled.");
    }
}
