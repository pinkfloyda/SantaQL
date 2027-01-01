use std::path::PathBuf;

use crossterm::event::KeyCode;
use santaql::plan::Catalog;

use super::prompt_completion::{PromptCompletion, load_path};

pub(super) const HELP: &str = "\
load PATH       Load a file or directory, or refresh one that changed
catalog         Show relation names and absolute paths
schema [TABLE]  Show all schemas or one relation
query           Open or focus a query draft
new             Open a new query tab
close           Close the active query tab
tab NUMBER      Switch to a query tab by number
clear           Clear the current output pane
history         Show this session's commands
help            Show commands and keys
quit            Exit the workspace

Use quotes around a path with spaces. Click Query on the welcome screen to open a draft.
Click Query or press Ctrl+R to run the draft. Shift+Tab cycles focus.
Click [+] or press Ctrl+T for a new tab. Click a tab's [x] or press Ctrl+D to close it.
Closing a tab that has text asks once more, because drafts are not saved.
Press Tab after load or schema for paths or table names. Esc clears the prompt.
Press Up and Down at the command prompt to browse history. Ctrl+L clears output.
In the draft, use i to insert, Esc for Normal mode, v to select text, and V to select lines.
In Normal mode, use : for commands.
Scroll over Hotkeys (Vim-like) for more. Click [x] to hide it and [ Hotkeys ] to reopen it.
Use Ctrl+P for the previous tab and Ctrl+N for the next. Ctrl+] also moves to the next tab.
In Normal mode, cuts and yanks use the same paste buffer.
Use hjkl, w/b/e, 0/$ and gg/G to move.
Use O/o to insert a line before/after the current line, or A to append at line end.
Use dw to cut up to the next word, including intervening spaces.
Use d$ to cut to line end and dd to cut the current line.
Yank with yy/yw/y$. Use p/P to paste after/before the cursor or below/above for whole lines.
In a suggestion list, Tab or arrows select, Enter accepts, and Esc dismisses.
Ctrl+Space requests suggestions. Use Up / Down or j / k to scroll the output.
Drag or Shift-click to select in either pane. Use Ctrl+A / Ctrl+C / Ctrl+V to select all, copy, or paste.
On macOS, Command+A / Command+C / Command+V also work when forwarded.
Right-click to copy the selection. If needed, use the terminal's Paste command.";

pub(super) enum Command<'a> {
    Load(PathBuf),
    Catalog,
    Schema(Option<&'a str>),
    Query,
    New,
    Close,
    Tab(usize),
    Clear,
    History,
    Help,
    Quit,
}

impl<'a> Command<'a> {
    pub fn parse(input: &'a str) -> Result<Option<Self>, &'static str> {
        let input = input.trim();
        let (name, arg) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
        let arg = arg.trim();
        let command = match (name, arg) {
            ("", "") => return Ok(None),
            ("load", "") => return Err("Usage: load PATH"),
            ("load", _) => Self::Load(load_path(unquote(arg)?)),
            ("catalog", "") => Self::Catalog,
            ("schema", "") => Self::Schema(None),
            ("schema", _) => Self::Schema(Some(unquote(arg)?)),
            ("query", "") => Self::Query,
            ("new", "") => Self::New,
            ("close", "") => Self::Close,
            ("tab", number) => Self::Tab(number.parse().map_err(|_| "Usage: tab NUMBER")?),
            ("clear", "") => Self::Clear,
            ("history", "") => Self::History,
            ("help", "") => Self::Help,
            ("quit", "") => Self::Quit,
            ("catalog" | "query" | "new" | "close" | "clear" | "history" | "help" | "quit", _) => {
                return Err("This command takes no arguments.");
            }
            _ => return Err("Unknown command. Enter help to see the available commands."),
        };
        Ok(Some(command))
    }
}

fn unquote(text: &str) -> Result<&str, &'static str> {
    let mut chars = text.chars();
    if let Some(quote @ ('"' | '\'' | '`')) = chars.next() {
        let inner = chars
            .as_str()
            .strip_suffix(quote)
            .ok_or("Missing closing quote.")?;
        if inner.is_empty() {
            return Err("Expected a nonempty name or path.");
        }
        Ok(inner)
    } else {
        Ok(text)
    }
}

#[derive(Default)]
pub(super) struct Prompt {
    chars: Vec<char>,
    pub cursor: usize,
    pub entries: Vec<String>,
    pub selected: Option<usize>,
    pub completion: Option<PromptCompletion>,
    saved: (Vec<char>, usize),
}

impl Prompt {
    pub fn key(&mut self, key: KeyCode) {
        if key == KeyCode::Esc {
            self.completion = None;
            self.finish_browsing();
            self.chars.clear();
            self.cursor = 0;
            return;
        }
        if let Some(completion) = &mut self.completion {
            match key {
                KeyCode::Up | KeyCode::Down => {
                    completion.step(key == KeyCode::Down);
                    return;
                }
                _ => self.completion = None,
            }
        }
        match key {
            KeyCode::Up => self.older(),
            KeyCode::Down => self.newer(),
            KeyCode::Char(ch) => {
                self.finish_browsing();
                self.chars.insert(self.cursor, ch);
                self.cursor += 1;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.finish_browsing();
                self.cursor -= 1;
                self.chars.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.chars.len() => {
                self.finish_browsing();
                self.chars.remove(self.cursor);
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.chars.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.chars.len(),
            _ => {}
        }
    }

    pub fn paste(&mut self, text: &str) {
        for ch in text.chars().filter(|ch| !ch.is_control()) {
            self.key(KeyCode::Char(ch));
        }
    }

    pub fn complete(&mut self, catalog: &Catalog) {
        if let Some(completion) = &mut self.completion {
            completion.step(true);
            return;
        }
        let Some(completion) = PromptCompletion::suggest(&self.text(), self.cursor, catalog) else {
            return;
        };
        self.finish_browsing();
        let unique = completion.items.len() == 1;
        self.completion = Some(completion);
        if unique {
            self.accept_completion();
        }
    }

    pub fn accept_completion(&mut self) -> bool {
        let Some(completion) = self.completion.take() else {
            return false;
        };
        let candidate = &completion.items[completion.selected];
        self.chars.truncate(completion.start);
        self.chars.extend(candidate.argument.chars());
        self.cursor = completion.start + candidate.cursor;
        true
    }

    pub fn dismiss_popup(&mut self) {
        self.completion = None;
        self.dismiss_history();
    }

    pub fn submit(&mut self) -> String {
        self.completion = None;
        let input: String = std::mem::take(&mut self.chars).into_iter().collect();
        self.cursor = 0;
        self.finish_browsing();
        if !input.trim().is_empty() && self.entries.last() != Some(&input) {
            self.entries.push(input.clone());
        }
        input
    }

    pub fn dismiss_history(&mut self) {
        if self.selected.take().is_some() {
            (self.chars, self.cursor) = std::mem::take(&mut self.saved);
        }
    }

    fn finish_browsing(&mut self) {
        self.selected = None;
        self.saved = Default::default();
    }

    fn older(&mut self) {
        if let Some(index) = self.selected {
            self.recall(index.saturating_sub(1));
        } else if !self.entries.is_empty() {
            self.saved = (std::mem::take(&mut self.chars), self.cursor);
            self.recall(self.entries.len() - 1);
        }
    }

    fn newer(&mut self) {
        if let Some(index) = self.selected {
            if index + 1 < self.entries.len() {
                self.recall(index + 1);
            } else {
                self.dismiss_history();
            }
        }
    }

    fn recall(&mut self, index: usize) {
        self.chars = self.entries[index].chars().collect();
        self.cursor = self.chars.len();
        self.selected = Some(index);
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_clears_the_command_even_with_suggestions_open() {
        let catalog = Catalog::from([("Hotel".into(), vec![]), ("Hostel".into(), vec![])]);
        let mut prompt = Prompt::default();
        prompt.paste("schema H");
        prompt.complete(&catalog);
        assert!(prompt.completion.is_some());
        prompt.key(KeyCode::Esc);
        assert!(prompt.completion.is_none());
        assert!(prompt.text().is_empty());
        assert_eq!(prompt.cursor, 0);
    }

    #[test]
    fn table_completion_cycles_and_preserves_table_names_with_spaces() {
        let catalog = Catalog::from([("Hotel".into(), vec![]), ("Hotel Archive".into(), vec![])]);
        let mut prompt = Prompt::default();
        prompt.paste("schema");
        prompt.complete(&catalog);
        assert_eq!(prompt.text(), "schema");
        prompt.key(KeyCode::Up);
        assert!(prompt.accept_completion());
        assert_eq!(prompt.text(), "schema \"Hotel Archive\"");
        assert!(matches!(
            Command::parse(&prompt.submit()),
            Ok(Some(Command::Schema(Some("Hotel Archive"))))
        ));

        prompt.paste("schema hotel a");
        prompt.complete(&catalog);
        assert!(prompt.completion.is_none());
        assert_eq!(prompt.text(), "schema \"Hotel Archive\"");
    }

    #[test]
    fn path_completion_keeps_the_rest_of_a_path_when_editing_in_the_middle() {
        let catalog = Catalog::new();
        let mut prompt = Prompt::default();
        let root = env!("CARGO_MANIFEST_DIR");
        let prefix = format!("load \"{root}/examples/trav");
        prompt.paste(&format!("{prefix}XX/hotels\""));
        prompt.cursor = prefix.chars().count();
        prompt.complete(&catalog);
        assert_eq!(
            prompt.text(),
            format!("load \"{root}/examples/travel/hotels\"")
        );
        let before: String = prompt.text().chars().take(prompt.cursor).collect();
        assert!(before.ends_with("/travel"));

        prompt.submit();
        prompt.paste("load ~");
        if std::env::home_dir().is_some() {
            prompt.complete(&catalog);
            assert_eq!(
                prompt.text(),
                format!("load ~{}", std::path::MAIN_SEPARATOR)
            );
        }
    }

    #[test]
    fn history_restores_the_unfinished_line_and_can_submit_a_recalled_command() {
        let mut prompt = Prompt::default();
        prompt.paste("catalog");
        assert_eq!(prompt.submit(), "catalog");
        prompt.paste("schema Hotel");
        prompt.submit();
        prompt.paste("load hôt");
        prompt.key(KeyCode::Left);
        let cursor = prompt.cursor;
        prompt.key(KeyCode::Up);
        assert_eq!(prompt.text(), "schema Hotel");
        prompt.key(KeyCode::Up);
        assert_eq!(prompt.text(), "catalog");
        prompt.key(KeyCode::Down);
        prompt.key(KeyCode::Down);
        assert_eq!(prompt.text(), "load hôt");
        assert_eq!(prompt.cursor, cursor);
        prompt.key(KeyCode::Up);
        prompt.key(KeyCode::Esc);
        assert_eq!(prompt.text(), "");
        prompt.key(KeyCode::Up);
        assert_eq!(prompt.submit(), "schema Hotel");
        assert_eq!(prompt.entries, ["catalog", "schema Hotel"]);
    }
}
