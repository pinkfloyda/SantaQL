use std::{
    env, fs,
    path::{self, PathBuf},
};

use santaql::plan::Catalog;

use super::session::is_data_file;

pub(super) fn load_path(text: &str) -> PathBuf {
    if let Some(rest) = text.strip_prefix('~')
        && rest.starts_with(path::is_separator)
        && let Some(home) = env::home_dir()
    {
        return home.join(rest.trim_start_matches(path::is_separator));
    }
    PathBuf::from(text)
}

pub(super) struct PromptCompletion {
    pub title: &'static str,
    pub items: Vec<Candidate>,
    pub selected: usize,
    pub start: usize,
}

pub(super) struct Candidate {
    pub label: String,
    pub argument: String,
    pub cursor: usize,
}

impl PromptCompletion {
    pub fn suggest(input: &str, cursor: usize, catalog: &Catalog) -> Option<Self> {
        let cursor = input
            .char_indices()
            .nth(cursor)
            .map_or(input.len(), |(pos, _)| pos);
        let input_without_indent = input.trim_start();
        let split = input_without_indent.split_once(char::is_whitespace);
        let (command, rest) = split.unwrap_or((input_without_indent, ""));
        let argument = rest.trim_start();
        let start = input.len() - argument.len();
        if cursor < start {
            return None;
        }
        let quote = argument.chars().next().filter(|ch| is_quote(*ch));
        let (raw, before) = if let Some(quote) = quote {
            let raw = &argument[quote.len_utf8()..];
            let raw = raw.strip_suffix(quote).unwrap_or(raw);
            let prefix_len = cursor
                .saturating_sub(start + quote.len_utf8())
                .min(raw.len());
            (raw, &raw[..prefix_len])
        } else {
            (argument, &argument[..cursor - start])
        };

        let (title, mut items) = match command {
            "load" => (" Paths ", paths(raw, before, quote)),
            "schema" => {
                let prefix = before.to_lowercase();
                let items = catalog
                    .keys()
                    .filter(|name| {
                        !name.chars().any(char::is_control)
                            && name.to_lowercase().starts_with(&prefix)
                    })
                    .map(|name| {
                        Candidate::new(name.clone(), name.clone(), name.len(), quote, false)
                    })
                    .collect();
                (" Tables ", items)
            }
            _ => return None,
        };
        if split.is_none() {
            for item in &mut items {
                item.argument.insert(0, ' ');
                item.cursor += 1;
            }
        }
        (!items.is_empty()).then_some(Self {
            title,
            items,
            selected: 0,
            start: input[..start].chars().count(),
        })
    }

    pub fn step(&mut self, forward: bool) {
        let len = self.items.len();
        self.selected = if forward {
            (self.selected + 1) % len
        } else {
            (self.selected + len - 1) % len
        };
    }
}

impl Candidate {
    fn new(
        label: String,
        value: String,
        caret: usize,
        quote: Option<char>,
        continue_path: bool,
    ) -> Self {
        let quote = quote.or_else(|| {
            (value.chars().any(char::is_whitespace) || value.starts_with(is_quote)).then_some('"')
        });
        let mut cursor = value[..caret].chars().count();
        let argument = if let Some(quote) = quote {
            cursor += if continue_path { 1 } else { 2 };
            format!("{quote}{value}{quote}")
        } else {
            value
        };
        Self {
            label,
            argument,
            cursor,
        }
    }
}

fn is_quote(ch: char) -> bool {
    matches!(ch, '"' | '\'' | '`')
}

fn paths(raw: &str, before: &str, quote: Option<char>) -> Vec<Candidate> {
    let (parent, prefix) = before
        .rsplit_once(path::is_separator)
        .map_or(("", before), |(_, prefix)| {
            before.split_at(before.len() - prefix.len())
        });
    let after = &raw[before.len()..];
    let tail = after
        .find(path::is_separator)
        .map_or("", |pos| &after[pos..]);
    let separator = parent.chars().next_back().unwrap_or(path::MAIN_SEPARATOR);
    let offer = |name: &str, directory: bool| {
        let label = if directory {
            format!("{name}{separator}")
        } else {
            name.to_owned()
        };
        let value = if tail.is_empty() {
            format!("{parent}{label}")
        } else {
            format!("{parent}{name}{tail}")
        };
        let caret = value.len() - tail.len();
        Candidate::new(label, value, caret, quote, directory)
    };
    if parent.is_empty() && prefix == "~" && tail.is_empty() && env::home_dir().is_some() {
        return vec![offer("~", true)];
    }

    let directory = if parent.is_empty() {
        PathBuf::from(".")
    } else {
        load_path(parent)
    };
    if matches!(prefix, "." | "..") && tail.is_empty() && directory.is_dir() {
        return vec![offer(prefix, true)];
    }
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(prefix)
            || (name.starts_with('.') && !prefix.starts_with('.'))
            || name.chars().any(char::is_control)
        {
            continue;
        }
        let Ok(mut kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            let Ok(metadata) = entry.path().metadata() else {
                continue;
            };
            kind = metadata.file_type();
        }
        if kind.is_dir() || (tail.is_empty() && kind.is_file() && is_data_file(&entry.path())) {
            items.push(offer(name, kind.is_dir()));
        }
    }
    items.sort_by(|left, right| left.label.cmp(&right.label));
    items
}
