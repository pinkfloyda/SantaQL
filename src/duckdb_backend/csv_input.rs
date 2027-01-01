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
}

impl Dialect {
    pub(super) fn detected(
        delimiter: &str,
        quote: &str,
        escape: &str,
        comment: &str,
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
        })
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

    pub(super) fn validate(self, path: &Path, inferred_width: Option<usize>) -> Result<()> {
        let mut dialect = self;
        if inferred_width.is_none_or(|width| width <= 1) {
            // A ragged multi-column file can win sniffing as one column
            // under an unrelated delimiter. Ask what the original header
            // says under the delimiters supported by automatic inference.
            let mut strongest = 0;
            for delimiter in [self.delimiter, b',', b';', b'\t', b'|'] {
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
        self.validate_records(path, None)
    }

    fn validate_records(self, path: &Path, inferred_width: Option<usize>) -> Result<()> {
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
        }
        if let Some(inferred) = inferred_width
            && inferred != expected
        {
            return error(format!(
                "{}: CSV header record 1: expected {expected} fields, found {inferred} after dialect inference",
                path.display()
            ));
        }
        Ok(())
    }

    /// Title lines above a header can make the whole file sniff as one column.
    /// Treat the first split record as a header when the next record has the
    /// same width. Uneven punctuation in one-column text does not match.
    fn reject_title_lines(self, path: &Path) -> Result<()> {
        for delimiter in *b",;\t|" {
            let option = Self {
                delimiter,
                quote: self.quote.or(Some(b'"')),
                ..self
            };
            let mut reader = option.reader(path)?;
            let mut row = StringRecord::new();
            let mut header = None;
            for number in 1..=TITLE_SEARCH_RECORDS + 1 {
                if !reader
                    .read_record(&mut row)
                    .map_err(|error| csv_error(path, error))?
                {
                    break;
                }
                match header {
                    Some((record, width)) => {
                        if row.len() == width {
                            return error(format!(
                                "{}: CSV record 1 has one field, but record {record} starts a table of {width} fields separated by {:?}; \
                                 remove the lines above the header, or quote the values if this is a one-column file",
                                path.display(),
                                char::from(delimiter)
                            ));
                        }
                        break;
                    }
                    None if row.len() > 1 => header = Some((number, row.len())),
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
