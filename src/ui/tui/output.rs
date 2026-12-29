use std::ops::Range;

use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Screen rows refer to the original string, so wrapping never adds copied newlines.
#[derive(Default)]
pub(super) struct Wrapped {
    pub width: u16,
    pub rows: Vec<Range<usize>>,
}

impl Wrapped {
    pub fn new(text: &str, width: u16) -> Self {
        let mut rows = Vec::new();
        let mut offset = 0;
        let limit = usize::from(width.max(1));
        for line in text.split('\n') {
            let mut start = 0;
            let mut cells = 0;
            let mut word_break = None;
            let mut seen_word = false;
            for (index, glyph) in line.grapheme_indices(true) {
                let count = glyph_width(glyph);
                if cells + count > limit && index > start {
                    let (end, before_break) = word_break.take().unwrap_or((index, cells));
                    rows.push(offset + start..offset + end);
                    start = end;
                    cells -= before_break;
                    seen_word = start != index;
                }
                cells += count;
                if glyph.chars().all(char::is_whitespace) {
                    if seen_word {
                        word_break = Some((index + glyph.len(), cells));
                    }
                } else {
                    seen_word = true;
                }
            }
            rows.push(offset + start..offset + line.len());
            offset += line.len() + 1;
        }
        Self { width, rows }
    }

    pub fn hit(&self, text: &str, row: usize, column: usize) -> Range<usize> {
        let Some(range) = self.rows.get(row) else {
            return text.len()..text.len();
        };
        let mut cells = 0;
        for (index, glyph) in text[range.clone()].grapheme_indices(true) {
            cells += glyph_width(glyph);
            if column < cells {
                let start = range.start + index;
                return start..start + glyph.len();
            }
        }
        range.end..range.end
    }
}

pub(super) fn line<'a>(
    text: &'a str,
    row: Range<usize>,
    selected: &Range<usize>,
    style: Style,
) -> Line<'a> {
    let visible = |range: Range<usize>, style| {
        let mut span = Span::styled(&text[range], style);
        if span.content.chars().any(char::is_control) {
            span.content = span
                .content
                .chars()
                .fold(String::new(), |mut display, ch| {
                    match ch {
                        '\t' => display.push_str("    "),
                        ch if ch.is_control() => display.push('�'),
                        ch => display.push(ch),
                    }
                    display
                })
                .into();
        }
        span
    };
    let start = selected.start.max(row.start);
    let end = selected.end.min(row.end);
    if start < end {
        Line::from(vec![
            visible(row.start..start, style),
            visible(start..end, style.reversed()),
            visible(end..row.end, style),
        ])
    } else {
        Line::from(visible(row, style))
    }
}

fn glyph_width(glyph: &str) -> usize {
    match glyph {
        "\t" => 4,
        _ if glyph.chars().any(char::is_control) => glyph.chars().count(),
        _ => UnicodeWidthStr::width(glyph),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_words_and_maps_columns_back_to_source_bytes() {
        let text = "wide 界e\u{301}x\nnext";
        let layout = Wrapped::new(text, 5);
        let lines: Vec<_> = layout
            .rows
            .iter()
            .map(|range| &text[range.clone()])
            .collect();
        assert_eq!(lines, ["wide ", "界e\u{301}x", "next"]);
        assert_eq!(&text[layout.hit(text, 1, 1)], "界");
        assert_eq!(&text[layout.hit(text, 1, 2)], "e\u{301}");
        let start = layout.hit(text, 0, 3).start;
        let end = layout.hit(text, 2, 1).end;
        assert_eq!(&text[start..end], "e 界e\u{301}x\nne");
    }
}
