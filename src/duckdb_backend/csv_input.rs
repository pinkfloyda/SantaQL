use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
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
    comment: Option<u8>,
    /// The file type names the delimiter, so do not look for another one.
    fixed: bool,
}

/// What a column's text says beyond the type DuckDB infers from it.
#[derive(Clone, Default)]
pub(super) struct Contents {
    pub(super) non_finite: bool,
    codes: bool,
    numbers: bool,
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

    /// Every present value is digits, a capital E, and digits, such as 12E4.
    /// Lowercase exponents and those with a sign or point remain numbers.
    pub(super) fn only_codes(&self) -> bool {
        self.codes && !self.numbers
    }
}

impl Dialect {
    pub(super) fn detected(
        delimiter: &str,
        quote: &str,
        escape: &str,
        comment: &str,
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
            comment: byte(comment)?,
            fixed,
        })
    }

    fn delimiters(&self) -> &'static [u8] {
        if self.fixed { b"\t" } else { b",;\t|" }
    }

    fn reader(self, path: &Path) -> Result<csv::Reader<std::fs::File>> {
        ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(self.delimiter)
            .quoting(self.quote.is_some())
            .quote(self.quote.unwrap_or(b'"'))
            .double_quote(self.escape.is_none() || self.escape == self.quote)
            .escape(self.escape.filter(|escape| Some(*escape) != self.quote))
            .comment(self.comment)
            .from_path(path)
            .map_err(|error| csv_error(path, error))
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
                        let number = |text: &str| text.trim().parse::<f64>().is_ok();
                        let certain = matches!(delimiter, b',' | b'\t')
                            || names
                                .iter()
                                .zip(&row)
                                .any(|(name, value)| !number(name) && number(value));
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

pub(super) fn leading_blank_lines(path: &Path) -> Result<usize> {
    let mut reader = BufReader::new(File::open(path).map_err(super::io_error(path))?);
    if reader
        .fill_buf()
        .map_err(super::io_error(path))?
        .starts_with(b"\xef\xbb\xbf")
    {
        reader.consume(3);
    }
    let mut bytes = reader.bytes().peekable();
    let mut count = 0;
    while let Some(byte) = bytes.next().transpose().map_err(super::io_error(path))? {
        match byte {
            b'\n' => count += 1,
            b'\r' => {
                count += 1;
                if matches!(bytes.peek(), Some(Ok(b'\n'))) {
                    bytes.next();
                }
            }
            _ => break,
        }
    }
    Ok(count)
}

fn csv_error(path: &Path, error: csv::Error) -> Error {
    Error(format!("{}: {error}", path.display()))
}
