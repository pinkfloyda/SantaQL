use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use edtui::{
    EditorEventHandler, EditorMode, EditorState, Index2, RowIndex,
    actions::{
        Chainable, CopySelection, DeleteChar, DeleteCharForward, InsertChar, MoveToEndOfLine,
        MoveWordForwardToEndOfWord, SwitchMode, delete::DeleteToEndOfLine,
    },
    events::{KeyEventHandler, KeyEventRegister, KeyInput},
};
use santaql::plan::Catalog;

use super::completion::Completion;

pub(super) struct Editor {
    pub state: EditorState,
    pub completion: Option<Completion>,
    handler: EditorEventHandler,
    opened: bool,
    yank_start: Option<Index2>,
}

impl Editor {
    pub fn new() -> Self {
        let mut keys = KeyEventHandler::vim_mode();
        keys.insert(
            KeyEventRegister::n(vec![KeyInput::new('d'), KeyInput::new('$')]),
            DeleteToEndOfLine,
        );
        keys.insert(
            KeyEventRegister::n(vec![KeyInput::new('y'), KeyInput::new('w')]),
            SwitchMode(EditorMode::Visual)
                .chain(MoveWordForwardToEndOfWord(1))
                .chain(CopySelection)
                .chain(SwitchMode(EditorMode::Normal)),
        );
        keys.insert(
            KeyEventRegister::n(vec![KeyInput::new('y'), KeyInput::new('$')]),
            SwitchMode(EditorMode::Visual)
                .chain(MoveToEndOfLine())
                .chain(CopySelection)
                .chain(SwitchMode(EditorMode::Normal)),
        );
        Self {
            state: EditorState::default(),
            completion: None,
            handler: EditorEventHandler::new(keys),
            opened: false,
            yank_start: None,
        }
    }

    pub fn open(&mut self, catalog: &Catalog) {
        if !self.opened {
            self.state.execute(SwitchMode(EditorMode::Insert));
            self.opened = true;
        }
        self.refresh(catalog);
    }

    pub fn enter_normal(&mut self) {
        self.completion = None;
        self.yank_start = None;
        self.handler.on_key_event(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut self.state,
        );
    }

    pub fn text(&self) -> String {
        self.state
            .lines
            .iter_row()
            .map(|row| row.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn select_all(&mut self) {
        self.completion = None;
        self.yank_start = None;
        let lines = &self.state.lines;
        if lines.len() <= 1 && lines.last_row().is_none_or(Vec::is_empty) {
            return;
        }
        let row = lines.last_row_index();
        let end = Index2::new(row, lines.last_col_index(row));
        self.state.execute(SwitchMode(EditorMode::Normal));
        self.state.execute(SwitchMode(EditorMode::Visual));
        if let Some(selection) = &mut self.state.selection {
            selection.start = Index2::new(0, 0);
            selection.end = end;
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        self.state
            .selection
            .as_ref()
            .map(|selection| selection.copy_from(&self.state.lines).into())
    }

    fn before_cursor(&self) -> String {
        let cursor = self.state.cursor;
        self.state
            .lines
            .iter_row()
            .take(cursor.row + 1)
            .enumerate()
            .map(|(index, row)| {
                let end = if index == cursor.row {
                    cursor.col.min(row.len())
                } else {
                    row.len()
                };
                row[..end].iter().collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn refresh(&mut self, catalog: &Catalog) {
        self.completion = (self.state.mode == EditorMode::Insert)
            .then(|| Completion::suggest(&self.before_cursor(), catalog))
            .flatten();
    }

    pub fn key(&mut self, key: KeyEvent, catalog: &Catalog) {
        if let Some(completion) = &mut self.completion {
            match key.code {
                KeyCode::Up => {
                    completion.step(false);
                    return;
                }
                KeyCode::Tab | KeyCode::Down => {
                    completion.step(true);
                    return;
                }
                KeyCode::Esc => {
                    self.completion = None;
                    return;
                }
                KeyCode::Enter => {
                    self.accept();
                    return;
                }
                _ => {}
            }
        }
        let auto_complete = self.completion.is_some()
            || matches!(key.code, KeyCode::Char(_) | KeyCode::Backspace)
            || key.code == KeyCode::Null;
        let yank_start = self.yank_start.take();
        if self.state.mode == EditorMode::Normal
            && key.code == KeyCode::Char('y')
            && yank_start.is_none()
        {
            self.yank_start = Some(self.state.cursor);
        }
        if self.state.mode == EditorMode::Insert && key.code == KeyCode::Tab {
            self.insert("  ");
        } else if !(key.code == KeyCode::Char(' ') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.handler.on_key_event(key, &mut self.state);
        }
        if let Some(start) = yank_start
            && matches!(key.code, KeyCode::Char('w' | '$'))
        {
            self.state.cursor = start;
        }
        if auto_complete {
            self.refresh(catalog);
        } else {
            self.completion = None;
        }
    }

    fn accept(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        let cursor = self.state.cursor;
        if let Some(row) = self.state.lines.get(RowIndex::new(cursor.row)) {
            let suffix = row
                .iter()
                .skip(cursor.col)
                .take_while(|ch| ch.is_alphanumeric() || **ch == '_')
                .count();
            if suffix > 0 {
                self.state.execute(DeleteCharForward(suffix));
            }
        }
        if completion.replace_chars > 0 {
            self.state.execute(DeleteChar(completion.replace_chars));
        }
        self.insert(&completion.items[completion.selected].value);
    }

    fn insert(&mut self, text: &str) {
        for ch in text.chars() {
            self.state.execute(InsertChar(ch));
        }
    }

    pub fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
            .collect();
        if self.state.mode == EditorMode::Insert {
            self.insert(&text);
        } else {
            self.handler.on_paste_event(text, &mut self.state);
        }
        self.completion = None;
    }

    pub fn mouse(&mut self, mut mouse: MouseEvent) {
        self.completion = None;
        if mouse.kind == MouseEventKind::Down(MouseButton::Left)
            && mouse.modifiers.contains(KeyModifiers::SHIFT)
        {
            // Use the editor's drag mapping to extend from its cursor or current selection.
            mouse.kind = MouseEventKind::Drag(MouseButton::Left);
        }
        self.handler.on_mouse_event(mouse, &mut self.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use santaql::plan::{Field, Kind, Type};

    fn press(editor: &mut Editor, catalog: &Catalog, code: KeyCode) {
        editor.key(KeyEvent::new(code, KeyModifiers::NONE), catalog);
    }

    #[test]
    fn draft_shift_click_extends_from_the_original_click_across_lines() {
        use edtui::EditorView;
        use ratatui::{Terminal, backend::TestBackend};

        let mut editor = Editor::new();
        editor.open(&Catalog::new());
        editor.paste("first\nsecond\nthird");
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
        terminal
            .draw(|frame| frame.render_widget(EditorView::new(&mut editor.state), frame.area()))
            .unwrap();

        let left = MouseButton::Left;
        editor.mouse(MouseEvent {
            kind: MouseEventKind::Down(left),
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        editor.mouse(MouseEvent {
            kind: MouseEventKind::Up(left),
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        editor.mouse(MouseEvent {
            kind: MouseEventKind::Down(left),
            column: 3,
            row: 2,
            modifiers: KeyModifiers::SHIFT,
        });
        assert_eq!(
            editor.selected_text().as_deref(),
            Some("irst\nsecond\nthir")
        );
        editor.mouse(MouseEvent {
            kind: MouseEventKind::Down(left),
            column: 2,
            row: 1,
            modifiers: KeyModifiers::SHIFT,
        });
        assert_eq!(editor.selected_text().as_deref(), Some("irst\nsec"));
    }

    #[test]
    fn completion_wraps_replaces_midword_and_dismisses_before_leaving_insert() {
        let catalog = [(
            "Hotel".into(),
            vec![
                Field::new("name", Type::new(Kind::String, false)),
                Field::new("nightly", Type::new(Kind::Integer, false)),
            ],
        )]
        .into_iter()
        .collect();
        let mut editor = Editor::new();
        editor.open(&catalog);
        editor.paste("Hotel { nXX }");
        editor.state.cursor.col = 9;
        editor.refresh(&catalog);
        press(&mut editor, &catalog, KeyCode::Up);
        assert_eq!(editor.completion.as_ref().unwrap().selected, 1);
        press(&mut editor, &catalog, KeyCode::Enter);
        assert_eq!(editor.text(), "Hotel { nightly }");
        editor.refresh(&catalog);
        assert!(editor.completion.is_some());
        press(&mut editor, &catalog, KeyCode::Esc);
        assert_eq!(editor.state.mode, EditorMode::Insert);
        press(&mut editor, &catalog, KeyCode::Esc);
        assert_eq!(editor.state.mode, EditorMode::Normal);
    }

    #[test]
    fn enter_after_a_complete_value_starts_a_new_line() {
        let integer = Type::new(Kind::Integer, false);
        let fields = vec![Field::new("b", integer.clone()), Field::new("id", integer)];
        let catalog = Catalog::from([("J".into(), fields)]);
        let mut editor = Editor::new();
        editor.open(&catalog);
        for ch in "J | order by id ".chars() {
            press(&mut editor, &catalog, KeyCode::Char(ch));
        }
        press(&mut editor, &catalog, KeyCode::Enter);
        assert_eq!(editor.text(), "J | order by id \n");
    }

    #[test]
    fn vim_keys_keep_a_local_yank_and_preserve_multiline_text() {
        let catalog = Catalog::new();
        let mut editor = Editor::new();
        editor.open(&catalog);
        editor.paste("Hotel {\r\n  name\r\n}");
        assert_eq!(editor.text(), "Hotel {\n  name\n}");
        press(&mut editor, &catalog, KeyCode::Esc);
        for ch in "ggjjk0yyp".chars() {
            press(&mut editor, &catalog, KeyCode::Char(ch));
        }
        assert_eq!(editor.text(), "Hotel {\n  name\n  name\n}");
    }

    #[test]
    fn delete_motions_cut_into_the_paste_buffer() {
        let catalog = Catalog::new();
        let mut editor = Editor::new();
        editor.open(&catalog);
        editor.paste("alpha   beta gamma\nnext");
        press(&mut editor, &catalog, KeyCode::Esc);
        for ch in "gg0dw".chars() {
            press(&mut editor, &catalog, KeyCode::Char(ch));
        }
        assert_eq!(editor.text(), "beta gamma\nnext");
        editor.key(
            KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT),
            &catalog,
        );
        assert_eq!(editor.text(), "alpha   beta gamma\nnext");

        for ch in "0wwd$".chars() {
            press(&mut editor, &catalog, KeyCode::Char(ch));
        }
        assert_eq!(editor.text(), "alpha   beta \nnext");
        press(&mut editor, &catalog, KeyCode::Char('p'));
        assert_eq!(editor.text(), "alpha   beta gamma\nnext");

        let mut empty = Editor::new();
        empty.open(&catalog);
        press(&mut empty, &catalog, KeyCode::Esc);
        for ch in "d$".chars() {
            press(&mut empty, &catalog, KeyCode::Char(ch));
        }
        assert_eq!(empty.text(), "");
    }
}
