use std::env;

use edtui::{EditorMode, EditorTheme, EditorView, LineNumbers};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Text as WidgetText},
    widgets::{Block, Clear, List, ListItem, ListState, Paragraph},
};

use super::{
    app::{App, Focus, Output, Text},
    command::HELP,
};

const QUERY_BUTTON: &str = "[ Query ]";
const CLOSE_BUTTON: &str = "[x]";
const DRAFT_KEYS_BUTTON: &str = "[ Hotkeys ]";
const DRAFT_KEYS_TITLE: &str = "Hotkeys (Vim-like)";
const DRAFT_HINT_WIDTH: u16 = 42;
const VIM_KEYS: &[(&str, &str)] = &[
    ("i / Esc", "Insert / Normal mode"),
    ("", "Below are for Normal mode only"),
    ("v / V", "Select characters / lines"),
    ("h j k l", "Left / down / up / right"),
    ("w b e", "Next word / back / word end"),
    ("0 / $", "Line start / end"),
    ("gg / G", "First / last line"),
    ("O / o", "Line before / after current"),
    ("A", "Append at end of line"),
    ("x", "Delete character"),
    ("dw", "Cut to next word, with spaces"),
    ("d$", "Cut to end of line"),
    ("dd", "Cut current line"),
    ("yw / yy", "Yank (copy) word / line"),
    ("p / P", "Paste after / before cursor"),
    ("u", "Undo"),
];
const WORDMARK: &str = concat!("{SantaQL}  v", env!("CARGO_PKG_VERSION"));
const BRAND_GREEN: Color = Color::Rgb(160, 223, 179);
const BRAND_BACKGROUND: Color = Color::Rgb(17, 28, 23);

#[derive(Clone, Copy)]
pub(super) enum TabAction {
    New,
    Select(usize),
    Close(usize),
    Previous,
    Next,
}

struct TabControl {
    area: Rect,
    action: TabAction,
    label: String,
}

#[derive(Default)]
pub(super) struct Areas {
    header: Rect,
    tab_bar: Rect,
    tabs: Vec<TabControl>,
    pub editor: Rect,
    pub output: Rect,
    pub command: Rect,
    pub query_button: Rect,
    pub draft_hint: Rect,
    pub draft_hint_button: Rect,
    status: Rect,
    keys: Rect,
}

impl Areas {
    fn arrange(screen: Rect, app: &App) -> Self {
        let header_height = if !app.editing() && screen.height >= 15 {
            6
        } else {
            1
        };
        let keys_height = u16::from(screen.height >= 7);
        let status_height = u16::from(screen.height >= 5);
        let tab_height = u16::from(screen.height >= 8);
        let [header, tab_bar, body, command, status, keys] = Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(tab_height),
            Constraint::Min(0),
            Constraint::Length(if screen.height >= 11 { 3 } else { 1 }),
            Constraint::Length(status_height),
            Constraint::Length(keys_height),
        ])
        .areas(screen);

        let (editor, output) = if !app.editing() {
            (Rect::ZERO, body)
        } else if body.width >= 96 {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(52), Constraint::Percentage(48)])
                    .areas(body);
            (left, right)
        } else if body.height >= 12 {
            let [top, bottom] =
                Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)])
                    .areas(body);
            (top, bottom)
        } else if app.focus == Focus::Editor {
            (body, Rect::ZERO)
        } else {
            (Rect::ZERO, body)
        };
        let button_width = QUERY_BUTTON.len() as u16;
        let inset = u16::from(header_height > 1);
        let query_button = if app.editing() {
            let title_width = Line::from(" Draft · VISUAL LINE ").width() as u16;
            if editor.height >= 3 && editor.width >= title_width + button_width + 3 {
                Rect::new(editor.right() - button_width - 1, editor.y, button_width, 1)
            } else {
                Rect::ZERO
            }
        } else if header.height > inset && header.width > WORDMARK.len() as u16 + button_width {
            Rect::new(
                header.right() - button_width - inset,
                header.y + inset,
                button_width,
                1,
            )
        } else {
            Rect::ZERO
        };
        let hint_height = (VIM_KEYS.len() as u16 + 2).min(editor.height.saturating_sub(5));
        let (draft_hint, draft_hint_button) = if hint_height >= 4
            && editor.width >= DRAFT_HINT_WIDTH + 2
            && let Some(tab) = app.tabs.current()
        {
            let right = editor.right();
            let bottom = editor.bottom();
            if tab.show_draft_hint {
                let hint = Rect::new(
                    right - DRAFT_HINT_WIDTH,
                    bottom - hint_height,
                    DRAFT_HINT_WIDTH,
                    hint_height,
                );
                let width = CLOSE_BUTTON.len() as u16;
                let close = Rect::new(hint.right() - width - 1, hint.y, width, 1);
                (hint, close)
            } else {
                let width = DRAFT_KEYS_BUTTON.len() as u16;
                (
                    Rect::ZERO,
                    Rect::new(right - width - 1, bottom - 1, width, 1),
                )
            }
        } else {
            (Rect::ZERO, Rect::ZERO)
        };
        Self {
            header,
            tab_bar,
            tabs: tab_controls(tab_bar, app),
            editor,
            output,
            command,
            query_button,
            draft_hint,
            draft_hint_button,
            status,
            keys,
        }
    }

    pub fn tab_action(&self, point: Position) -> Option<TabAction> {
        self.tabs
            .iter()
            .find(|tab| tab.area.contains(point))
            .map(|tab| tab.action)
    }

    pub fn draft_hint_scroll_limit(&self) -> usize {
        VIM_KEYS
            .len()
            .saturating_sub(usize::from(self.draft_hint.height.saturating_sub(2)))
    }
}

fn tab_controls(area: Rect, app: &App) -> Vec<TabControl> {
    if area.is_empty() || area.width < 3 {
        return Vec::new();
    }
    let mut controls = vec![TabControl {
        area: Rect::new(area.x, area.y, 3, 1),
        action: TabAction::New,
        label: "[+]".into(),
    }];
    let labels: Vec<_> = app
        .tabs
        .items
        .iter()
        .map(|tab| format!(" Query {} ", tab.id))
        .collect();
    let width = |label: &String| label.len() + 4; // Close button and gap.
    let total: usize = labels.iter().map(width).sum();
    let mut x = area.x + 4;
    let mut end = area.right();
    if total > usize::from(end.saturating_sub(x)) && end.saturating_sub(x) >= 16 {
        controls.extend([
            TabControl {
                area: Rect::new(x, area.y, 3, 1),
                action: TabAction::Previous,
                label: "[<]".into(),
            },
            TabControl {
                area: Rect::new(end - 3, area.y, 3, 1),
                action: TabAction::Next,
                label: "[>]".into(),
            },
        ]);
        x += 4;
        end -= 4;
    }
    let space = usize::from(end.saturating_sub(x));
    if space < 4 || labels.is_empty() {
        return controls;
    }
    let mut through_active: usize = labels[..=app.tabs.active].iter().map(width).sum();
    let mut start = 0;
    while through_active > space && start < app.tabs.active {
        through_active -= width(&labels[start]);
        start += 1;
    }
    for (tab, label) in app.tabs.items.iter().zip(labels).skip(start) {
        let available = end.saturating_sub(x);
        if available < 4 {
            break;
        }
        let label_width = label.len() as u16;
        if label_width + 3 > available
            && app.tabs.current().is_none_or(|active| active.id != tab.id)
        {
            break;
        }
        let label_width = label_width.min(available - 3);
        let label = if label.len() > usize::from(label_width) {
            tab.id.to_string()
        } else {
            label
        };
        controls.extend([
            TabControl {
                area: Rect::new(x, area.y, label_width, 1),
                action: TabAction::Select(tab.id),
                label,
            },
            TabControl {
                area: Rect::new(x + label_width, area.y, 3, 1),
                action: TabAction::Close(tab.id),
                label: "[x]".into(),
            },
        ]);
        x = x.saturating_add(label_width + 4);
    }
    controls
}

pub(super) struct View {
    color: bool,
    ascii: bool,
    brand: Style,
    draft_hint_style: Style,
}

impl View {
    pub fn new() -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .filter_map(env::var_os)
            .find(|value| !value.is_empty());
        let ascii = locale.is_some_and(|value| value == "C" || value == "POSIX");
        let color = env::var_os("NO_COLOR").is_none_or(|value| value.is_empty());
        let mut brand = Style::new().bold();
        let mut draft_hint_style = Style::new();
        if color {
            let term = env::var("TERM").unwrap_or_default();
            let truecolor = env::var("COLORTERM").is_ok_and(|value| {
                value.eq_ignore_ascii_case("truecolor") || value.eq_ignore_ascii_case("24bit")
            }) || term.ends_with("-direct");
            brand = if truecolor {
                brand.fg(BRAND_GREEN).bg(BRAND_BACKGROUND)
            } else {
                brand.fg(Color::Green)
            };
            let focus_background = if truecolor {
                Color::Rgb(22, 83, 91)
            } else if term.ends_with("-256color") {
                Color::Indexed(23)
            } else {
                Color::Cyan
            };
            draft_hint_style = draft_hint_style.fg(Color::White).bg(focus_background);
        }
        Self {
            color,
            ascii,
            brand,
            draft_hint_style,
        }
    }

    pub fn draw(&self, frame: &mut Frame, app: &mut App) -> Areas {
        let areas = Areas::arrange(frame.area(), app);
        self.header(frame, &areas, app);
        self.tabs(frame, &areas, app);
        self.editor(frame, &areas, app);
        self.output(frame, areas.output, app);
        self.command(frame, areas.command, app);
        let query_style = if app.editing() && app.active() {
            Style::new().dim()
        } else {
            self.brand.reversed()
        };
        frame.render_widget(
            Paragraph::new(QUERY_BUTTON).style(query_style),
            areas.query_button,
        );
        self.draft_hint(frame, &areas, app);
        frame.render_widget(
            Paragraph::new(display_text(&app.status())).style(self.style(Color::Yellow)),
            areas.status,
        );
        let keys = if app.focus == Focus::Command && app.prompt.completion.is_some() {
            "Tab / arrows Select   Enter Accept   Esc Dismiss"
        } else if app.focus == Focus::Command {
            "Shift+Tab Focus   Tab Complete   Up/Down History   quit Exit"
        } else if app.focus == Focus::Editor
            && app
                .tabs
                .current()
                .is_some_and(|tab| tab.editor.completion.is_some())
        {
            "Tab / arrows Select   Enter Accept   Esc Dismiss"
        } else if app.draft_is_normal() {
            "Ctrl+R Run   Shift+Tab Focus   Ctrl+T New   Ctrl+C Close   Ctrl+P / Ctrl+N Tabs"
        } else {
            "Ctrl+R Run   Shift+Tab Focus   Ctrl+T New   Ctrl+C Close"
        };
        frame.render_widget(Paragraph::new(keys).style(Style::new().dim()), areas.keys);
        self.prompt_popup(frame, &areas, app);
        areas
    }

    fn header(&self, frame: &mut Frame, areas: &Areas, app: &App) {
        let header = areas.header;
        let (label_area, text) = if header.height >= 6 {
            let top = Block::bordered();
            let inner = top.inner(header);
            frame.render_widget(top, header);
            (
                inner,
                format!("     /\\\n    /  \\___o\n   /_______\\\n   {WORDMARK}"),
            )
        } else {
            let end = if app.editing() || areas.query_button.is_empty() {
                header.right()
            } else {
                areas.query_button.left() - 1
            };
            (
                Rect::new(header.x, header.y, end - header.x, header.height),
                WORDMARK.to_owned(),
            )
        };
        frame.render_widget(Paragraph::new(text).style(self.brand), label_area);
        if label_area.width >= 30 {
            frame.render_widget(
                Paragraph::new(app.table_count()).right_aligned(),
                Rect::new(
                    label_area.right() - 12,
                    label_area.bottom().saturating_sub(1),
                    12,
                    1,
                ),
            );
        }
    }

    fn tabs(&self, frame: &mut Frame, areas: &Areas, app: &App) {
        let current = app.tabs.current().map(|tab| tab.id);
        for control in &areas.tabs {
            let style = match control.action {
                TabAction::Select(id) | TabAction::Close(id) if current == Some(id) => {
                    self.style(Color::Cyan).bold().reversed()
                }
                _ => Style::new().bold(),
            };
            frame.render_widget(
                Paragraph::new(control.label.as_str()).style(style),
                control.area,
            );
        }
    }

    fn prompt_popup(&self, frame: &mut Frame, areas: &Areas, app: &App) {
        if app.focus != Focus::Command {
            return;
        }
        let completion = app.prompt.completion.as_ref();
        let (title, len, selected) = if let Some(menu) = completion {
            (menu.title, menu.items.len(), menu.selected)
        } else if let Some(selected) = app.prompt.selected {
            (" Command history ", app.prompt.entries.len(), selected)
        } else {
            return;
        };
        let label = |index: usize| match completion {
            Some(menu) => menu.items[index].label.as_str(),
            None => app.prompt.entries[index].as_str(),
        };
        let available = areas.command.y.saturating_sub(areas.tab_bar.bottom());
        let count = usize::from(available.saturating_sub(2)).min(6).min(len);
        if count == 0 || areas.command.width < 8 {
            let area = if available > 0 {
                Rect::new(areas.command.x, areas.command.y - 1, areas.command.width, 1)
            } else {
                areas.keys
            };
            frame.render_widget(Clear, area);
            frame.render_widget(
                Paragraph::new(format!("> {}", display_text(label(selected))))
                    .style(Style::new().reversed()),
                area,
            );
            return;
        }

        let start = (len - count).min(selected);
        let visible = start..start + count;
        let width = visible
            .clone()
            .map(|index| Line::from(label(index)).width())
            .max()
            .unwrap_or(0);
        let width = (width + 4)
            .max(title.len() + 2)
            .min(usize::from(areas.command.width)) as u16;
        let height = count as u16 + 2;
        let area = Rect::new(areas.command.x, areas.command.y - height, width, height);
        let list = List::new(visible.map(|index| ListItem::new(display_text(label(index)))))
            .block(self.block(title, true))
            .highlight_style(Style::new().reversed())
            .highlight_symbol("> ");
        let mut state = ListState::default().with_selected(Some(selected - start));
        frame.render_widget(Clear, area);
        frame.render_stateful_widget(list, area, &mut state);
    }

    fn draft_hint(&self, frame: &mut Frame, areas: &Areas, app: &App) {
        let (button, button_style) = if areas.draft_hint.is_empty() {
            (DRAFT_KEYS_BUTTON, self.brand.reversed())
        } else {
            let count = usize::from(areas.draft_hint.height - 2);
            let offset = app
                .tabs
                .current()
                .map_or(0, |tab| tab.draft_hint_offset)
                .min(areas.draft_hint_scroll_limit());
            let title = if count < VIM_KEYS.len() {
                format!(
                    " {DRAFT_KEYS_TITLE} · scroll {}/{} ",
                    offset + 1,
                    VIM_KEYS.len()
                )
            } else {
                format!(" {DRAFT_KEYS_TITLE} ")
            };
            let inner_width = usize::from(areas.draft_hint.width - 2);
            let lines: Vec<_> = VIM_KEYS
                .iter()
                .skip(offset)
                .take(count)
                .map(|(key, action)| {
                    Line::from(if key.is_empty() {
                        let tail = "─".repeat(inner_width.saturating_sub(action.len() + 4));
                        format!("── {action} {tail}")
                    } else {
                        format!(" {key:<8} {action}")
                    })
                })
                .collect();
            frame.render_widget(Clear, areas.draft_hint);
            frame.render_widget(
                Paragraph::new(lines).style(self.draft_hint_style).block(
                    Block::bordered()
                        .border_set(border::Set {
                            top_right: "┤",
                            bottom_left: "┴",
                            ..border::PLAIN
                        })
                        .title(title)
                        .style(self.draft_hint_style),
                ),
                areas.draft_hint,
            );
            (CLOSE_BUTTON, self.draft_hint_style.bold().reversed())
        };
        frame.render_widget(
            Paragraph::new(button).style(button_style),
            areas.draft_hint_button,
        );
    }

    fn editor(&self, frame: &mut Frame, areas: &Areas, app: &mut App) {
        let area = areas.editor;
        if area.is_empty() {
            return;
        }
        let focused = app.focus == Focus::Editor;
        let Some(tab) = app.tabs.current_mut() else {
            return;
        };
        let editor = &mut tab.editor;
        let mode = match editor.state.mode {
            EditorMode::Normal => "NORMAL",
            EditorMode::Insert => "INSERT",
            EditorMode::Visual
                if editor
                    .state
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.line_mode) =>
            {
                "VISUAL LINE"
            }
            EditorMode::Visual => "VISUAL",
            EditorMode::Search => "SEARCH",
        };
        let block = self.block(format!(" Draft · {mode} "), focused);
        let mut inner = block.inner(area);
        if !areas.draft_hint.is_empty() {
            inner.height = areas.draft_hint.y.saturating_sub(inner.y);
        }
        frame.render_widget(block, area);
        let mut theme = EditorTheme::default()
            .base(Style::default())
            .line_numbers_style(Style::new().dim())
            .selection_style(Style::new().reversed())
            .cursor_style(Style::new().reversed())
            .hide_status_line();
        if !focused {
            theme = theme.hide_cursor();
        }
        frame.render_widget(
            EditorView::new(&mut editor.state)
                .theme(theme)
                .line_numbers(LineNumbers::Absolute),
            inner,
        );

        let (Some(menu), Some(cursor)) =
            (&editor.completion, editor.state.cursor_screen_position())
        else {
            return;
        };
        if !focused {
            return;
        }
        let below = inner.bottom().saturating_sub(cursor.y.saturating_add(1));
        let above = cursor.y.saturating_sub(inner.top());
        let available = above.max(below);
        if available == 0 || inner.width < 4 {
            editor.completion = None;
            return;
        }
        if available < 3 {
            let item = &menu.items[menu.selected];
            let row = if below > 0 {
                cursor.y + 1
            } else {
                cursor.y - 1
            };
            let compact = Rect::new(inner.x, row, inner.width, 1);
            frame.render_widget(Clear, compact);
            frame.render_widget(
                Paragraph::new(format!("> {}  {}", item.value, item.detail))
                    .style(Style::new().reversed()),
                compact,
            );
            return;
        }
        let width = (menu
            .items
            .iter()
            .map(|item| Line::from(format!("{}  {}", item.value, item.detail)).width())
            .max()
            .unwrap_or(0)
            + 4)
        .clamp(4, usize::from(inner.width)) as u16;
        let slots = (menu.items.len().min(6) as u16 + 2).min(available);
        let x = cursor.x.clamp(inner.left(), inner.right() - width);
        let y = if slots <= below {
            cursor.y + 1
        } else {
            cursor.y.saturating_sub(slots)
        };
        let popup = Rect::new(x, y, width, slots);
        let items = menu
            .items
            .iter()
            .map(|item| ListItem::new(format!("{}  {}", item.value, item.detail)));
        let list = List::new(items)
            .block(self.block(" Suggestions ", true))
            .highlight_style(Style::new().reversed())
            .highlight_symbol(if self.ascii { "> " } else { "› " });
        let mut state = ListState::default().with_selected(Some(menu.selected));
        frame.render_widget(Clear, popup);
        frame.render_stateful_widget(list, popup, &mut state);
    }

    fn output(&self, frame: &mut Frame, area: Rect, app: &App) {
        if area.is_empty() {
            return;
        }
        let panel = app.panel();
        let (label, color) = match &panel.output {
            Output::Welcome => ("Welcome", Color::Reset),
            Output::Empty => ("Output", Color::Reset),
            Output::Load(_) => ("Load", Color::Blue),
            Output::Catalog(_) => ("Catalog", Color::Blue),
            Output::Schema(_) => ("Schema", Color::Blue),
            Output::Help => ("Help", Color::Blue),
            Output::History(_) => ("History", Color::Blue),
            Output::Results => ("Results", Color::Green),
            Output::Error(_) => ("Error", Color::Yellow),
        };
        let title = if matches!(panel.output, Output::Results) && panel.last_results.is_some() {
            format!(" {label} · {} ", panel.last_run)
        } else {
            format!(" {label} ")
        };
        let block = self.block(title, app.focus == Focus::Output);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let limit = usize::from(inner.height);
        let offset = panel
            .scroll
            .0
            .min(panel.lines().saturating_sub(limit.max(1)));
        let render = |text: &Text| {
            display_text(
                &text
                    .remaining(offset)
                    .lines()
                    .take(limit)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
        let content =
            match &panel.output {
                Output::Welcome => WidgetText::from("Load a file or directory to start."),
                Output::Empty => WidgetText::default(),
                Output::Help => WidgetText::from(
                    HELP.lines()
                        .skip(offset)
                        .take(limit)
                        .map(Line::from)
                        .collect::<Vec<_>>(),
                ),
                Output::Load(text)
                | Output::Catalog(text)
                | Output::Schema(text)
                | Output::History(text) => WidgetText::from(render(text)),
                Output::Results => WidgetText::from(panel.last_results.as_ref().map_or_else(
                    || "Click Query or press Ctrl+R to run the draft.".into(),
                    render,
                )),
                Output::Error(error) => {
                    let mut lines = Vec::new();
                    if offset < error.len() {
                        lines.extend(
                            error
                                .remaining(offset)
                                .lines()
                                .take(limit)
                                .map(|line| Line::from(display_text(line))),
                        );
                    }
                    if let Some(previous) = &panel.last_results {
                        if offset <= error.len() {
                            lines.push(Line::default());
                        }
                        if offset <= error.len() + 1 {
                            lines.push(Line::styled(
                                format!("Last results · {}", panel.last_run),
                                self.style(Color::Green).bold(),
                            ));
                        }
                        let rows = previous.remaining(offset.saturating_sub(error.len() + 2));
                        lines.extend(rows.lines().take(limit.saturating_sub(lines.len())).map(
                            |line| Line::styled(display_text(line), self.style(Color::Green)),
                        ));
                    }
                    WidgetText::from(lines)
                }
            };
        frame.render_widget(
            Paragraph::new(content)
                .style(self.style(color))
                .scroll((0, panel.scroll.1)),
            inner,
        );
    }

    fn command(&self, frame: &mut Frame, area: Rect, app: &App) {
        let focused = app.focus == Focus::Command;
        let inner = if area.height >= 3 {
            let block = self.block(" Command ", focused);
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        } else {
            area
        };
        if inner.is_empty() {
            return;
        }
        let input = app.prompt.text();
        let prefix = "santaql> ";
        let before: String = input.chars().take(app.prompt.cursor).collect();
        let cursor = Line::from(before).width().saturating_add(prefix.len());
        let scroll = cursor.saturating_sub(usize::from(inner.width) - 1);
        frame.render_widget(
            Paragraph::new(format!("{prefix}{input}"))
                .scroll((0, scroll.min(u16::MAX.into()) as u16)),
            inner,
        );
        if focused {
            let column = (cursor - scroll) as u16;
            frame.set_cursor_position(Position::new(inner.x + column, inner.y));
        }
    }

    fn style(&self, color: Color) -> Style {
        if self.color {
            Style::new().fg(color)
        } else {
            Style::new()
        }
    }

    fn block(&self, title: impl Into<Line<'static>>, focused: bool) -> Block<'static> {
        let accent = self.style(Color::Cyan).add_modifier(Modifier::BOLD);
        let title = title.into();
        let style = if focused { accent } else { Style::default() };
        Block::bordered()
            .title(title.style(if focused { accent.reversed() } else { style }))
            .border_style(style)
    }
}

fn display_text(text: &str) -> String {
    text.chars()
        .map(|ch| {
            if ch.is_control() && !matches!(ch, '\n' | '\t') {
                '�'
            } else {
                ch
            }
        })
        .collect()
}
