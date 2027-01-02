use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use csv::{ReaderBuilder, StringRecord};

use crate::{Error, Result, error};

/// How many leading records to search for a table below title lines.
const TITLE_SEARCH_RECORDS: usize = 10;

#[derive(Clone, Copy)]
pub(super) struct Dialect {
    delimiter: u8,
    quote: Option<u8>,
    escape: Option<u8>,
    preamble: Preamble,
    /// The file type names the delimiter, so do not look for another one.
    fixed: bool,
}

/// Lines that start with `#` above the header. Only these are skipped: a later
/// line or value that holds the character is data.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Preamble {
    /// The delimiter DuckDB chose when it also found comments.
    delimiter: Option<u8>,
    /// Physical lines through the last comment, including blank ones.
    pub(super) lines: usize,
    offset: u64,
}

impl Preamble {
    /// The table starts at the first two neighboring lines with the same number
    /// of fields, so a header such as #id,amount is never taken for a comment.
    /// A line such as "# Exported Jan 1, by Jon" can have that number by chance.
    /// Numbers below names then show which line is the header.
    pub(super) fn find(path: &Path, tabs: bool, delimiter: Option<u8>) -> Result<Self> {
        Self::search(path, tabs, delimiter).map_err(super::io_error(path))
    }

    fn search(path: &Path, tabs: bool, detected: Option<u8>) -> std::io::Result<Self> {
        let none = Self {
            delimiter: detected,
            ..Self::default()
        };
        let mut reader = BufReader::new(File::open(path)?);
        let mut offset = 0;
        if reader.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
            reader.consume(3);
            offset = 3;
        }
        // The line before this one and the position before it.
        let mut previous: Option<(Vec<u8>, Self)> = None;
        // Comments can share their punctuation. Two of them start the table
        // only if the first line after the comments has the same width.
        // If the first is a note, it also needs numbers below its names.
        let mut comments: Option<(u8, usize, Self, Option<Vec<u8>>)> = None;
        // Where the table starts if a note is the header, and if the line below
        // it is. Keep that line, its delimiter, and whether it has the numbers.
        let mut unclear: Option<(Self, Self, Vec<u8>, u8, bool)> = None;
        let mut position = none;
        for lines in 1.. {
            let (line, length) = read_line(&mut reader)?;
            offset += length;
            if line.is_empty() && length > 0 {
                continue;
            }
            if let Some((note, below, names, delimiter, numbers)) = unclear {
                // Numbers below the note make it the header. Numbers below the
                // next line make that one the header.
                if numbers_below(&names, &line, delimiter) != numbers {
                    return Ok(if numbers { note } else { below });
                }
                return Err(std::io::Error::other(
                    "the line that starts with \"# \" could be a comment or the CSV header; \
                     remove the line if it is a comment, or remove \"# \" if it is the header",
                ));
            }
            let comment = line.starts_with(b"#");
            comments = comments.filter(|(delimiter, width, _, note)| {
                length == 0
                    || fields(&line, *delimiter).0.len() == *width
                        && (comment
                            || note
                                .as_ref()
                                .is_none_or(|names| numbers_below(names, &line, *delimiter)))
            });
            if let Some((_, _, start, _)) = &comments
                && !comment
            {
                return Ok(*start);
            }
            if let Some((names, start)) = &previous {
                let table = Dialect::candidates(tabs).iter().find(|&&delimiter| {
                    let (names, _) = fields(names, delimiter);
                    let (values, open) = fields(&line, delimiter);
                    // A quoted value can continue on the next line.
                    let same = names.len() == values.len()
                        || open && names.len() > values.len()
                        || length == 0;
                    names.len() > 1
                        && same
                        && (!splits_text(delimiter)
                            || detected == Some(delimiter)
                            || numbers_below_names(names.into_iter().zip(values)))
                });
                let note = names.starts_with(b"# ") || names.starts_with(b"#\t");
                match table {
                    Some(&delimiter) if comment => {
                        let names = note.then(|| names.clone());
                        if names
                            .as_ref()
                            .is_none_or(|names| numbers_below(names, &line, delimiter))
                        {
                            let width = fields(&line, delimiter).0.len();
                            comments = comments.or(Some((delimiter, width, *start, names)));
                        }
                    }
                    Some(&delimiter) if note && length > 0 => {
                        let numbers = numbers_below(names, &line, delimiter);
                        unclear = Some((*start, position, line, delimiter, numbers));
                        continue;
                    }
                    Some(_) => return Ok(*start),
                    None if !names.starts_with(b"#") => return Ok(none),
                    None => {}
                }
            } else if !comment {
                return Ok(none);
            }
            if length == 0 {
                return Ok(none);
            }
            previous = Some((line, position));
            position = Self {
                delimiter: detected,
                lines,
                offset,
            };
        }
        Ok(none)
    }
}

/// The fields of one line, and whether a quote stays open at its end.
fn fields(line: &[u8], delimiter: u8) -> (Vec<&[u8]>, bool) {
    let mut open = false;
    let fields = line
        .split(|byte| {
            open ^= *byte == b'"';
            *byte == delimiter && !open
        })
        .collect();
    (fields, open)
}

/// Semicolons and bars are common inside text.
fn splits_text(delimiter: u8) -> bool {
    matches!(delimiter, b';' | b'|')
}

fn numbers_below(names: &[u8], values: &[u8], delimiter: u8) -> bool {
    let (names, _) = fields(names, delimiter);
    numbers_below_names(names.into_iter().zip(fields(values, delimiter).0))
}

fn numbers_below_names<'a>(mut pairs: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> bool {
    // Inference reads quoted numbers as numbers too.
    let number = |text: &[u8]| {
        std::str::from_utf8(text).is_ok_and(|text| {
            let text = text.trim();
            let quoted = text
                .strip_prefix('"')
                .and_then(|text| text.strip_suffix('"'));
            quoted.unwrap_or(text).trim().parse::<f64>().is_ok()
        })
    };
    pairs.any(|(name, value)| !number(name) && number(value))
}

/// A line without its ending, and the bytes read including the ending.
fn read_line(reader: &mut impl BufRead) -> std::io::Result<(Vec<u8>, u64)> {
    let mut line = Vec::new();
    let mut length = 0;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok((line, length));
        }
        let end = buffer.iter().position(|byte| matches!(byte, b'\n' | b'\r'));
        let text = end.unwrap_or(buffer.len());
        line.extend_from_slice(&buffer[..text]);
        let Some(end) = end else {
            length += text as u64;
            reader.consume(text);
            continue;
        };
        let carriage = buffer[end] == b'\r';
        length += end as u64 + 1;
        reader.consume(end + 1);
        if carriage && reader.fill_buf()?.first() == Some(&b'\n') {
            length += 1;
            reader.consume(1);
        }
        return Ok((line, length));
    }
}

/// What a column's text says beyond the type DuckDB infers from it.
#[derive(Clone, Default)]
pub(super) struct Contents {
    pub(super) non_finite: bool,
    codes: bool,
    numbers: bool,
    /// A spelling such as 0x1F that only DuckDB reads as a number.
    prefixed: bool,
    /// A whole number that Float would round.
    rounded: bool,
}

impl Contents {
    fn add(&mut self, field: &[u8]) {
        let field = field.trim_ascii();
        let Some(last) = field.last() else {
            return;
        };
        if last.is_ascii_alphabetic() {
            let word = field.strip_prefix(b"-").or(field.strip_prefix(b"+"));
            let word = word.unwrap_or(field);
            self.non_finite |= [b"nan".as_slice(), b"inf", b"infinity"]
                .iter()
                .any(|name| word.eq_ignore_ascii_case(name));
        }
        if matches!(field, [b'0', b'x' | b'X' | b'b' | b'B', ..]) {
            self.prefixed = true;
        }
        if field.len() > 15 && !self.rounded {
            // Every whole number up to 2^53 is a distinct Float.
            let digits = field.strip_prefix(b"-").or(field.strip_prefix(b"+"));
            let digits = digits.unwrap_or(field);
            self.rounded = digits.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(digits)
                    .ok()
                    .and_then(|text| text.parse::<u64>().ok())
                    .is_none_or(|value| value > 1 << 53);
        }
        // One ordinary value settles the question for the whole column.
        if !self.numbers {
            let mut parts = field.split(|byte| *byte == b'E');
            let digits = |part: Option<&[u8]>| {
                part.is_some_and(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit))
            };
            let code = digits(parts.next()) && digits(parts.next()) && parts.next().is_none();
            self.codes |= code;
            self.numbers |= !code;
        }
    }

    /// Whether a column that DuckDB reads as numbers holds text. That is so if
    /// every present value is digits, a capital E, and digits, such as 12E4, if
    /// a value is hexadecimal or binary, or if it mixes NaN with whole numbers
    /// that Float would round. Other exponents remain numbers.
    pub(super) fn text(&self) -> bool {
        self.codes && !self.numbers || self.prefixed || self.non_finite && self.rounded
    }
}

impl Dialect {
    pub(super) fn detected(
        delimiter: &str,
        quote: &str,
        escape: &str,
        preamble: Preamble,
        fixed: bool,
    ) -> Result<Self> {
        let byte = |value: &str| match value.as_bytes() {
            b"" | b"(empty)" => Ok(None),
            [value] => Ok(Some(*value)),
            _ => error(format!("unsupported CSV dialect marker {value:?}")),
        };
        Ok(Self {
            delimiter: byte(delimiter)?.ok_or_else(|| Error("missing CSV delimiter".into()))?,
            quote: byte(quote)?,
            escape: byte(escape)?,
            preamble,
            fixed,
        })
    }

    fn candidates(tabs: bool) -> &'static [u8] {
        if tabs { b"\t" } else { b",;\t|" }
    }

    fn delimiters(&self) -> &'static [u8] {
        Self::candidates(self.fixed)
    }

    fn reader(self, path: &Path) -> Result<csv::Reader<File>> {
        let mut file = File::open(path).map_err(super::io_error(path))?;
        file.seek(SeekFrom::Start(self.preamble.offset))
            .map_err(super::io_error(path))?;
        Ok(ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(self.delimiter)
            .quoting(self.quote.is_some())
            .quote(self.quote.unwrap_or(b'"'))
            .double_quote(self.escape.is_none() || self.escape == self.quote)
            .escape(self.escape.filter(|escape| Some(*escape) != self.quote))
            .from_reader(file))
    }

    pub(super) fn validate(
        self,
        path: &Path,
        inferred_width: Option<usize>,
    ) -> Result<Vec<Contents>> {
        let mut dialect = self;
        if inferred_width.is_none_or(|width| width <= 1) {
            // A ragged multi-column file can win sniffing as one column
            // under an unrelated delimiter. Ask what the original header
            // says under the delimiters supported by automatic inference.
            let mut strongest = 0;
            for &delimiter in self.delimiters() {
                let option = Self {
                    delimiter,
                    quote: self.quote.or(Some(b'"')),
                    ..self
                };
                let mut header = StringRecord::new();
                let mut reader = option.reader(path)?;
                if reader
                    .read_record(&mut header)
                    .map_err(|error| csv_error(path, error))?
                    && header.len() > strongest
                {
                    strongest = header.len();
                    dialect = option;
                }
            }
            if strongest <= 1 {
                dialect = self;
            }
        }

        dialect.validate_records(path, inferred_width)
    }

    pub(super) fn validate_replacement(self, path: &Path) -> Result<()> {
        let preamble = self.preamble;
        if preamble.lines > 0 && Preamble::find(path, self.fixed, preamble.delimiter)? != preamble {
            return error(format!(
                "{}: the comment lines above the CSV header changed; load the file again",
                path.display()
            ));
        }
        self.validate_records(path, None).map(|_| ())
    }

    fn validate_records(self, path: &Path, inferred_width: Option<usize>) -> Result<Vec<Contents>> {
        let mut reader = self.reader(path)?;
        let mut row = StringRecord::new();
        if !reader
            .read_record(&mut row)
            .map_err(|error| csv_error(path, error))?
        {
            return error(format!("{}: CSV has no header record", path.display()));
        }
        let expected = row.len();
        if expected == 1 {
            self.reject_title_lines(path)?;
        }
        let mut contents = vec![Contents::default(); expected];
        let mut number = 1;
        while reader
            .read_record(&mut row)
            .map_err(|error| csv_error(path, error))?
        {
            number += 1;
            if row.len() != expected {
                return error(format!(
                    "{}: CSV record {number}: expected {expected} fields, found {}",
                    path.display(),
                    row.len()
                ));
            }
            for (content, field) in contents.iter_mut().zip(&row) {
                content.add(field.as_bytes());
            }
        }
        if let Some(inferred) = inferred_width
            && inferred != expected
        {
            return error(format!(
                "{}: CSV header record 1: expected {expected} fields, found {inferred} after dialect inference",
                path.display()
            ));
        }
        Ok(contents)
    }

    /// Title lines above a header can make the whole file sniff as one column.
    /// Treat the first split record as a header when the next record has the
    /// same width. Uneven punctuation in one-column text does not match.
    /// Semicolons and bars are common inside text, so those also need a column
    /// of numbers under a name.
    fn reject_title_lines(self, path: &Path) -> Result<()> {
        for &delimiter in self.delimiters() {
            let option = Self {
                delimiter,
                quote: self.quote.or(Some(b'"')),
                ..self
            };
            let mut reader = option.reader(path)?;
            let mut row = StringRecord::new();
            let mut header: Option<(usize, StringRecord)> = None;
            for number in 1..=TITLE_SEARCH_RECORDS + 1 {
                if !reader
                    .read_record(&mut row)
                    .map_err(|error| csv_error(path, error))?
                {
                    break;
                }
                match &header {
                    Some((record, names)) => {
                        let width = names.len();
                        let pairs = names.as_byte_record().iter().zip(row.as_byte_record());
                        let certain = !splits_text(delimiter) || numbers_below_names(pairs);
                        if row.len() == width && certain {
                            return error(format!(
                                "{}: CSV record 1 has one field, but record {record} starts a table of {width} fields separated by {:?}; \
                                 remove the lines above the header, or quote the values if this is a one-column file",
                                path.display(),
                                char::from(delimiter)
                            ));
                        }
                        break;
                    }
                    None if row.len() > 1 => header = Some((number, row.clone())),
                    None => {}
                }
            }
        }
        Ok(())
    }
}

/// Blank lines between the preamble, if any, and the header.
pub(super) fn leading_blank_lines(path: &Path, preamble: Preamble) -> Result<usize> {
    let count = || {
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(preamble.offset))?;
        let mut reader = BufReader::new(file);
        if reader.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
            reader.consume(3);
        }
        let mut count = 0;
        while let (line, 1..) = read_line(&mut reader.by_ref().take(3))?
            && line.is_empty()
        {
            count += 1;
        }
        Ok(count)
    };
    count().map_err(super::io_error(path))
}

fn csv_error(path: &Path, error: csv::Error) -> Error {
    Error(format!("{}: {error}", path.display()))
}
