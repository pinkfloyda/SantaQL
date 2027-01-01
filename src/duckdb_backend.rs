//! Local file catalog and execution using an embedded DuckDB connection.

mod csv_input;
mod json_schema;
mod sql;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::SystemTime,
};

use duckdb::{
    Connection,
    arrow::datatypes::{DataType, Fields, TimeUnit},
};
use serde::ser::{SerializeSeq, Serializer as _};
use serde_json::Value;

use crate::{
    Error, Result,
    bind::compile_with_unavailable,
    error,
    plan::{Catalog, Field, Kind, Plan, Schema, TimestampPrecision, Type},
};

const SESSION_SETTINGS: &str = "SET autoinstall_known_extensions = false;\n\
SET autoload_known_extensions = false;\n\
SET disabled_optimizers = 'cte_filter_pusher';";

pub struct Database {
    connection: Connection,
    sources: BTreeMap<String, Source>,
    catalog: Catalog,
    unavailable: BTreeMap<String, Error>,
}

struct Source {
    path: PathBuf,
    loaded: LoadStamp,
    reader: Reader,
    decimal_input: DecimalInput,
}

enum Reader {
    Fixed(String),
    Parquet {
        sql: String,
        stamp: Option<FileStamp>,
        fields: Fields,
    },
    JsonTokens {
        reader: String,
        integer_input: Option<IntegerInput>,
    },
    Csv {
        dialect: csv_input::Dialect,
        stamp: Option<FileStamp>,
        fixed: String,
        fallback: String,
        sampled: bool,
        inferred_numbers: BTreeSet<String>,
        declared_integers: BTreeSet<String>,
    },
}

impl Source {
    fn reader(&self) -> Result<(&str, Option<&BTreeSet<String>>)> {
        Ok(match &self.reader {
            Reader::Fixed(sql)
            | Reader::Parquet { sql, .. }
            | Reader::JsonTokens { reader: sql, .. } => (sql, None),
            Reader::Csv {
                dialect,
                stamp,
                fixed,
                fallback,
                sampled,
                inferred_numbers,
                ..
            } => {
                if stamp.is_some() && file_stamp(&self.path) == *stamp {
                    (fixed, sampled.then_some(inferred_numbers))
                } else {
                    dialect.validate_replacement(&self.path)?;
                    (fallback, Some(inferred_numbers))
                }
            }
        })
    }

    fn changed(&self) -> bool {
        load_stamp(&self.path) != self.loaded
    }

    fn parquet_fields(&self) -> Option<&Fields> {
        // If a registered file was replaced, lower the query with guarded
        // casts until the source is registered again.
        match &self.reader {
            Reader::Parquet { stamp, fields, .. }
                if stamp.is_some() && file_stamp(&self.path) == *stamp =>
            {
                Some(fields)
            }
            _ => None,
        }
    }
}

/// The data file and its schema sidecar as they were when loading began.
type LoadStamp = (Option<FileStamp>, Option<FileStamp>);

fn load_stamp(path: &Path) -> LoadStamp {
    (
        file_stamp(path),
        file_stamp(&path.with_extension("schema.json")),
    )
}

#[derive(PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(path).ok()?;
    Some(FileStamp {
        len: metadata.len(),
        modified: metadata.modified().ok()?,
        #[cfg(unix)]
        identity: (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DecimalInput {
    /// The reader already returns the declared Decimal type.
    Declared,
    /// Preserve the source spelling until representability is checked.
    Text,
    Csv,
    /// Check the physical numeric value read from Parquet.
    Native,
}

#[derive(Clone, Copy)]
enum IntegerInput {
    Sampled,
    Declared,
}

enum RegistrationError {
    Invalid(Error),
    UnsupportedParquetSchema(Error),
    InvalidParquet(Error),
    InvalidJsonSchema(Error),
    InvalidCsv(Error),
}

impl From<Error> for RegistrationError {
    fn from(error: Error) -> Self {
        Self::Invalid(error)
    }
}

impl RegistrationError {
    fn into_error(self) -> Error {
        match self {
            Self::Invalid(error)
            | Self::UnsupportedParquetSchema(error)
            | Self::InvalidParquet(error)
            | Self::InvalidJsonSchema(error)
            | Self::InvalidCsv(error) => error,
        }
    }
}

impl Database {
    pub fn new() -> Result<Self> {
        let connection = Connection::open_in_memory().map_err(duckdb_error)?;
        connection
            .execute_batch(SESSION_SETTINGS)
            .map_err(duckdb_error)?;
        Ok(Self {
            connection,
            sources: BTreeMap::new(),
            catalog: Catalog::new(),
            unavailable: BTreeMap::new(),
        })
    }

    pub fn open_folder(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_folder_with_sample(path, None)
    }

    /// Infer CSV and JSON schemas from a sample when a row count is supplied.
    /// Queries still read the full source, and Parquet always uses metadata.
    pub fn open_folder_with_sample(path: impl AsRef<Path>, sample: Option<usize>) -> Result<Self> {
        Self::load_folder(path.as_ref(), sample, false, None).map(|(database, _)| database)
    }

    /// Load usable sources and report the files that cannot be used: invalid or
    /// unsupported data, compressed files, and files that share a source name.
    pub fn open_folder_skipping_unsupported(
        path: impl AsRef<Path>,
        sample: Option<usize>,
    ) -> Result<(Self, Vec<Error>)> {
        Self::load_folder(path.as_ref(), sample, true, None)
    }

    /// Load only the sources that a query can refer to. File names are still
    /// checked for duplicates, but other files are not opened.
    pub fn open_folder_for_query(
        path: impl AsRef<Path>,
        sample: Option<usize>,
        query: &str,
    ) -> Result<(Self, Vec<Error>)> {
        let names = crate::parser::identifiers(query)?;
        Self::load_folder(path.as_ref(), sample, true, Some(&names))
    }

    fn load_folder(
        path: &Path,
        sample: Option<usize>,
        skip_unsupported: bool,
        only: Option<&BTreeSet<String>>,
    ) -> Result<(Self, Vec<Error>)> {
        if sample.is_some_and(|rows| rows == 0 || i64::try_from(rows).is_err()) {
            return error("schema sample size must be a positive signed 64-bit row count");
        }
        let mut database = Self::new()?;
        let mut names = BTreeMap::new();
        let mut compressed = Vec::new();
        let mut warnings = Vec::new();
        let mut paths = fs::read_dir(path)
            .map_err(io_error(path))?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_error(path))?;
        paths.sort();
        for path in paths {
            let Some(format) = Format::of(&path) else {
                compressed.extend(compressed_source(&path));
                continue;
            };
            if !path.is_file()
                || path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with('.') || name.ends_with(".schema.json"))
            {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|name| name.to_str())
                .ok_or_else(|| {
                    Error(format!("file name must be valid UTF-8: {}", path.display()))
                })?;
            let skip = only.is_some_and(|only| !only.contains(name));
            if let Some(first) = names.insert(name.to_owned(), path.clone()) {
                if !skip_unsupported {
                    return error(format!(
                        "duplicate source name {name:?} while registering {}",
                        path.display()
                    ));
                }
                if !skip {
                    // Neither file is a safe choice, so the name stays unusable.
                    let message = format!(
                        "duplicate source name {name:?}: {} and {}; rename one of them",
                        first.display(),
                        path.display()
                    );
                    database.sources.remove(name);
                    database.catalog.remove(name);
                    database
                        .unavailable
                        .insert(name.into(), Error(message.clone()));
                    warnings.push(Error(message));
                }
                continue;
            }
            if skip {
                continue;
            }
            match database.register(name, &path, format, sample) {
                Ok(()) => {}
                Err(RegistrationError::UnsupportedParquetSchema(error)) if skip_unsupported => {
                    warnings.push(error)
                }
                Err(
                    RegistrationError::InvalidJsonSchema(error)
                    | RegistrationError::InvalidCsv(error)
                    | RegistrationError::InvalidParquet(error),
                ) if skip_unsupported => {
                    warnings.push(Error(error.0.clone()));
                    database.unavailable.insert(name.into(), error);
                }
                Err(error) => return Err(error.into_error()),
            }
        }
        for (name, message) in compressed {
            if skip_unsupported
                && !names.contains_key(&name)
                && only.is_none_or(|only| only.contains(&name))
            {
                warnings.push(Error(message.clone()));
                database.unavailable.insert(name, Error(message));
            }
        }
        Ok((database, warnings))
    }

    pub fn register_file(&mut self, name: &str, path: impl AsRef<Path>) -> Result<()> {
        self.register_file_with_sample(name, path.as_ref(), None)
    }

    /// Load a source again if its file or schema sidecar changed. The earlier
    /// version stays available when the new one cannot be loaded.
    pub fn reload_sampled_file(&mut self, name: &str) -> Result<bool> {
        let Some(source) = self.sources.get(name) else {
            return error(format!("unknown relation {name:?}"));
        };
        if !source.changed() {
            return Ok(false);
        }
        let path = source.path.clone();
        let source = self.sources.remove(name);
        let schema = self.catalog.remove(name);
        let result = self.register_sampled_file(name, &path);
        if result.is_err() {
            self.unavailable.remove(name);
            self.sources
                .extend(source.map(|source| (name.into(), source)));
            self.catalog
                .extend(schema.map(|schema| (name.into(), schema)));
        }
        result.map(|()| true)
    }

    /// Loaded sources that a query names and whose files changed since loading.
    pub fn changed_sources(&self, query: &str) -> Result<Vec<String>> {
        Ok(crate::parser::identifiers(query)?
            .into_iter()
            .filter(|name| self.sources.get(name).is_some_and(Source::changed))
            .collect())
    }

    /// Infer an interactive source from at most a sample of its rows.
    pub fn register_sampled_file(&mut self, name: &str, path: impl AsRef<Path>) -> Result<()> {
        self.register_file_with_sample(name, path.as_ref(), Some(2048))
    }

    fn register_file_with_sample(
        &mut self,
        name: &str,
        path: &Path,
        sample: Option<usize>,
    ) -> Result<()> {
        let format = Format::of(path)
            .ok_or_else(|| Error(format!("unsupported file format: {}", path.display())))?;
        match self.register(name, path, format, sample) {
            Err(
                RegistrationError::InvalidJsonSchema(error)
                | RegistrationError::InvalidCsv(error)
                | RegistrationError::InvalidParquet(error),
            ) => {
                self.unavailable.insert(name.into(), Error(error.0.clone()));
                Err(error)
            }
            result => result.map_err(RegistrationError::into_error),
        }
    }

    fn register(
        &mut self,
        name: &str,
        path: &Path,
        format: Format,
        sample: Option<usize>,
    ) -> std::result::Result<(), RegistrationError> {
        if self.catalog.contains_key(name) {
            return Err(Error(format!(
                "duplicate source name {name:?} while registering {}",
                path.display()
            ))
            .into());
        }
        let path = path.canonicalize().map_err(io_error(path))?;
        let path_text = path
            .to_str()
            .ok_or_else(|| Error(format!("path must be valid UTF-8: {}", path.display())))?;
        let filename = sql::string(&literal_glob(path_text));
        let loaded = load_stamp(&path);
        let (reader, schema, decimal_input) = match format {
            Format::Csv | Format::Tsv => {
                let tabs = matches!(format, Format::Tsv);
                let (reader, schema) = self
                    .csv_source(&path, &filename, sample, tabs)
                    .map_err(RegistrationError::InvalidCsv)?;
                (reader, schema, DecimalInput::Csv)
            }
            Format::Parquet => {
                let stamp = file_stamp(&path);
                let sql = format!("read_parquet({filename})");
                let (schema, fields) = self.inspect_parquet(&sql, &path)?;
                (
                    Reader::Parquet { sql, stamp, fields },
                    schema,
                    DecimalInput::Native,
                )
            }
            Format::Json => {
                let (schema, integer_input, format) = json_schema::read(&path, sample)
                    .map_err(RegistrationError::InvalidJsonSchema)?;
                validate_schema(&schema).map_err(|error| {
                    RegistrationError::InvalidJsonSchema(Error(format!("{path_text}: {error}")))
                })?;
                let reader = if integer_input.is_some()
                    || schema
                        .iter()
                        .any(|field| sql::json_needs_tokens(&field.ty, false))
                {
                    let shared_tokens = schema.iter().any(|field| {
                        field.ty.kind != Kind::Integer
                            && sql::json_needs_tokens(&field.ty, integer_input.is_some())
                    });
                    Reader::JsonTokens {
                        reader: sql::json_token_reader(&filename, path_text, format, shared_tokens),
                        integer_input,
                    }
                } else {
                    let columns = schema
                        .iter()
                        .map(|field| {
                            format!(
                                "{}: {}",
                                sql::string(&field.name),
                                sql::string(&sql::data_type(&field.ty))
                            )
                        })
                        .collect::<Vec<_>>();
                    Reader::Fixed(format!(
                        "read_json({filename}, format = '{format}', columns = {{{}}}, records = true)",
                        columns.join(", ")
                    ))
                };
                (reader, schema, DecimalInput::Declared)
            }
        };
        validate_schema(&schema)?;
        self.unavailable.remove(name);
        self.catalog.insert(name.into(), schema);
        self.sources.insert(
            name.into(),
            Source {
                path,
                loaded,
                reader,
                decimal_input,
            },
        );
        Ok(())
    }

    fn csv_source(
        &self,
        path: &Path,
        filename: &str,
        sample: Option<usize>,
        tabs: bool,
    ) -> Result<(Reader, Schema)> {
        let stamp = file_stamp(path);
        let sample_size = sample.map_or(-1, |rows| rows as i64);
        // Text such as true, F, or yes says nothing about whether it was meant as
        // a Boolean, so it stays a String until a query or sidecar converts it.
        // DuckDB's Integer and Double inference treats zero-padded values as
        // identifiers, while its Decimal candidate accepts them as numbers.
        let options = |skip: usize| {
            format!(
                "{filename}, header = true, skip = {skip}, sample_size = {sample_size}, auto_type_candidates = ['BIGINT', 'DOUBLE', 'VARCHAR']"
            )
        };
        let sniff = |skip: usize, more: &str| {
            format!(
                "SELECT Delimiter, Quote, Escape, NewLineDelimiter, Comment, SkipRows, \
             to_json(list_transform(Columns, lambda col: [col.name, col.type]))::VARCHAR \
             FROM sniff_csv({}{}{more})",
                options(skip),
                if tabs { ", delim = '\t'" } else { "" }
            )
        };
        let detect = |sniff: String| {
            self.connection
                .query_row(&sniff, [], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, u32>(5)?,
                        row.get::<_, String>(6)?,
                    ))
                })
                .map_err(duckdb_error)
        };
        // DuckDB would drop every line that starts with a comment character and
        // cut values that contain it. Skip only the lines above the header.
        let plain = ", comment = ''";
        let mut preamble = csv_input::Preamble::find(path, tabs, None)?;
        let mut detected = detect(sniff(
            preamble.lines,
            if preamble.lines > 0 { plain } else { "" },
        ));
        if let Ok((delimiter, _, _, _, comment, ..)) = &detected
            && !matches!(comment.as_str(), "" | "(empty)")
        {
            let delimiter = delimiter.bytes().next();
            preamble = csv_input::Preamble::find(path, tabs, delimiter)?;
            detected = detect(sniff(preamble.lines, plain));
        }
        let (delimiter, quote, escape, newline, _, skip, columns) = match detected {
            Ok(detected) => detected,
            Err(error) => {
                let delimiter = if tabs { "\t" } else { "," };
                csv_input::Dialect::detected(delimiter, "\"", "", preamble, tabs)?
                    .validate(path, None)?;
                return Err(Error(format!("{}: {error}", path.display())));
            }
        };
        let detected: Vec<[String; 2]> = serde_json::from_str(&columns).map_err(|error| {
            Error(format!(
                "{}: invalid detected CSV columns: {error}",
                path.display()
            ))
        })?;
        let dialect = csv_input::Dialect::detected(&delimiter, &quote, &escape, preamble, tabs)
            .map_err(|error| Error(format!("{}: {error}", path.display())))?;
        let contents = dialect.validate(path, Some(detected.len()))?;
        if skip as usize != preamble.lines {
            return error(format!(
                "{}: CSV dialect inference would skip {skip} records before the header",
                path.display()
            ));
        }
        let mut schema = detected
            .into_iter()
            .zip(&contents)
            .map(|([name, physical], content)| {
                let kind = match physical.as_str() {
                    // Codes such as 12E4 would otherwise load as 120000.
                    "BIGINT" | "DOUBLE" if content.text() => Kind::String,
                    // Decimal has no NaN or infinity.
                    "BIGINT" | "DOUBLE" if content.non_finite => Kind::Float,
                    "BIGINT" => Kind::Integer,
                    // Keep the raw spelling and apply SantaQL's Decimal check
                    // during execution rather than converting it through Double.
                    "DOUBLE" => Kind::Decimal,
                    "VARCHAR" => Kind::String,
                    _ => {
                        return error(format!(
                            "{}: unsupported detected CSV type {physical} for {name:?}",
                            path.display()
                        ));
                    }
                };
                Ok(Field::new(name, Type::new(kind, true)))
            })
            .collect::<Result<Schema>>()?;

        let codes: Vec<_> = schema
            .iter()
            .zip(&contents)
            .filter(|(field, content)| field.ty.kind == Kind::String && content.text())
            .map(|(field, _)| field.name.clone())
            .collect();
        let sidecar = path.with_extension("schema.json");
        let mut declared_names = BTreeSet::new();
        if let Some(declarations) = json_schema::read_sidecar(&sidecar)? {
            for declaration in declarations {
                if matches!(declaration.ty.kind, Kind::Object(_) | Kind::List(_)) {
                    return error(format!(
                        "{}: CSV column {:?} requires a scalar type",
                        sidecar.display(),
                        declaration.name
                    ));
                }
                let field = schema
                    .iter_mut()
                    .find(|field| field.name == declaration.name)
                    .ok_or_else(|| {
                        Error(format!(
                            "{}: unknown CSV column {:?}",
                            sidecar.display(),
                            declaration.name
                        ))
                    })?;
                field.ty = declaration.ty;
                declared_names.insert(declaration.name);
            }
        }
        let inferred_numbers: BTreeSet<_> = schema
            .iter()
            .filter(|field| {
                matches!(field.ty.kind, Kind::Integer | Kind::Decimal | Kind::Float)
                    && !declared_names.contains(&field.name)
            })
            .map(|field| field.name.clone())
            .collect();
        let inferred_codes: BTreeSet<_> = codes
            .into_iter()
            .filter(|name| !declared_names.contains(name))
            .collect();
        let declared_integers: BTreeSet<_> = schema
            .iter()
            .filter(|field| field.ty.kind == Kind::Integer && declared_names.contains(&field.name))
            .map(|field| field.name.clone())
            .collect();
        let column = |field: &Field, check_zeros: bool| {
            let physical = if matches!(field.ty.kind, Kind::Decimal | Kind::Timestamp(_))
                || declared_names.contains(&field.name)
                || check_zeros && inferred_numbers.contains(&field.name)
            {
                "VARCHAR".into()
            } else {
                sql::data_type(&field.ty)
            };
            format!("{}: {}", sql::string(&field.name), sql::string(&physical))
        };
        let sampled = sample.is_some();
        let types = schema
            .iter()
            .map(|field| column(field, sampled))
            .collect::<Vec<_>>()
            .join(", ");
        // A loaded file can be replaced. In that case let the original reader
        // resolve the columns by name again rather than reading old positions.
        let overrides = schema
            .iter()
            .filter(|field| {
                declared_names.contains(&field.name)
                    || inferred_numbers.contains(&field.name)
                    || inferred_codes.contains(&field.name)
            })
            .map(|field| column(field, true))
            .collect::<Vec<_>>()
            .join(", ");
        let option = |value: &str| sql::string(if value == "(empty)" { "" } else { value });
        let options = format!(
            "{}, delim = {}, quote = {}, escape = {}, comment = ''",
            options(preamble.lines),
            option(&delimiter),
            option(&quote),
            option(&escape)
        );
        let fallback = if overrides.is_empty() {
            format!("read_csv_auto({options})")
        } else {
            format!("read_csv_auto({options}, types = {{{overrides}}})")
        };
        // With auto-detect disabled DuckDB consumes the first physical line
        // as the header. Skip only leading blank lines confirmed from input.
        let header_line = preamble.lines + csv_input::leading_blank_lines(path, preamble)?;
        let fixed = format!(
            "read_csv({filename}, auto_detect = false, header = true, delim = {}, quote = {}, \
             escape = {}, new_line = {}, comment = '', skip = {header_line}, columns = {{{types}}})",
            option(&delimiter),
            option(&quote),
            option(&escape),
            option(&newline),
        );
        Ok((
            Reader::Csv {
                dialect,
                stamp,
                fixed,
                fallback,
                sampled,
                inferred_numbers,
                declared_integers,
            },
            schema,
        ))
    }

    fn inspect_parquet(
        &self,
        source: &str,
        path: &Path,
    ) -> std::result::Result<(Schema, Fields), RegistrationError> {
        let read_error = |error| {
            RegistrationError::InvalidParquet(Error(format!(
                "{}: {}",
                path.display(),
                duckdb_error(error)
            )))
        };
        let mut statement = self
            .connection
            .prepare(&format!("SELECT * FROM {source} LIMIT 0"))
            .map_err(read_error)?;
        let rows = statement.query_arrow([]).map_err(read_error)?;
        let physical = rows.get_schema();
        let fields = physical.fields();
        let schema = fields
            .iter()
            .map(|field| arrow_field(field))
            .collect::<Result<_>>()
            .map_err(|error| {
                RegistrationError::UnsupportedParquetSchema(Error(format!(
                    "{}: {error}",
                    path.display()
                )))
            })?;
        Ok((schema, fields.clone()))
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn plan(&self, query: &str) -> Result<Plan> {
        compile_with_unavailable(query, &self.catalog, &self.unavailable)
    }

    pub fn sql(&self, plan: &Plan) -> Result<String> {
        validate_plan(plan, &mut BTreeSet::new())?;
        sql::lower(plan, &self.sources, &self.catalog)
    }

    pub fn sql_script(&self, plan: &Plan) -> Result<String> {
        Ok(format!("{SESSION_SETTINGS}\n{};", self.sql(plan)?))
    }

    pub fn execute(&self, plan: &Plan) -> Result<Vec<Value>> {
        let mut result = Vec::new();
        self.for_each_json_row(plan, |text| {
            result.push(parse_result_row(text)?);
            Ok(())
        })?;
        Ok(result)
    }

    /// Serialize one row at a time, buffering the final JSON until the query succeeds.
    pub fn execute_json(&self, plan: &Plan) -> Result<(String, usize)> {
        self.serialize_json(plan, || Ok(()))
    }

    pub fn interrupt_handle(&self) -> Arc<duckdb::InterruptHandle> {
        self.connection.interrupt_handle()
    }

    pub fn execute_json_cancellable(
        &self,
        plan: &Plan,
        cancelled: &AtomicBool,
    ) -> Result<(String, usize)> {
        self.serialize_json(plan, || {
            if cancelled.load(Ordering::Relaxed) {
                error("Query cancelled.")
            } else {
                Ok(())
            }
        })
    }

    fn serialize_json(
        &self,
        plan: &Plan,
        check_cancel: impl Fn() -> Result<()>,
    ) -> Result<(String, usize)> {
        check_cancel()?;
        let mut output = Vec::new();
        let mut serializer = serde_json::Serializer::pretty(&mut output);
        let serialize_error = |error| Error(format!("could not serialize query result: {error}"));
        let mut sequence = serializer.serialize_seq(None).map_err(serialize_error)?;
        let mut count = 0;
        self.for_each_json_row(plan, |text| {
            check_cancel()?;
            sequence
                .serialize_element(&parse_result_row(text)?)
                .map_err(serialize_error)?;
            count += 1;
            Ok(())
        })?;
        check_cancel()?;
        sequence.end().map_err(serialize_error)?;
        let text = String::from_utf8(output)
            .map_err(|error| Error(format!("invalid UTF-8 in serialized result: {error}")))?;
        Ok((text, count))
    }

    fn for_each_json_row(
        &self,
        plan: &Plan,
        mut visit: impl FnMut(&str) -> Result<()>,
    ) -> Result<()> {
        let query = self.sql(plan)?;
        let object = sql::json_row("santa_result", &plan.schema);
        let query = format!("SELECT to_json({object})::VARCHAR FROM ({query}) AS santa_result");
        let mut statement = self.connection.prepare(&query).map_err(duckdb_error)?;
        let mut rows = statement.query([]).map_err(duckdb_error)?;
        while let Some(row) = rows.next().map_err(duckdb_error)? {
            let text: String = row.get(0).map_err(duckdb_error)?;
            visit(&text)?;
        }
        Ok(())
    }

    pub fn run(&self, query: &str) -> Result<Vec<Value>> {
        self.execute(&self.plan(query)?)
    }
}

fn parse_result_row(text: &str) -> Result<Value> {
    serde_json::from_str(text)
        .map_err(|error| Error(format!("invalid DuckDB JSON result: {error}")))
}

#[derive(Clone, Copy)]
enum Format {
    Csv,
    Tsv,
    Json,
    Parquet,
}

impl Format {
    fn of(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "csv" => Some(Self::Csv),
            "tsv" => Some(Self::Tsv),
            "json" | "jsonl" | "ndjson" => Some(Self::Json),
            "parquet" | "pq" => Some(Self::Parquet),
            _ => None,
        }
    }
}

/// Explain why a compressed data file does not appear as a relation.
fn compressed_source(path: &Path) -> Option<(String, String)> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(extension.as_str(), "gz" | "zst" | "bz2" | "xz" | "zip") {
        return None;
    }
    let inner = Path::new(path.file_stem()?);
    Format::of(inner)?;
    let name = inner.file_stem()?.to_str()?;
    (!name.starts_with('.')).then(|| {
        (
            name.to_owned(),
            format!(
                "{}: compressed files are not supported; decompress it to {}",
                path.display(),
                inner.display()
            ),
        )
    })
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let path = PathBuf::from(path);
    move |error| Error(format!("{}: {error}", path.display()))
}

fn duckdb_error(error: duckdb::Error) -> Error {
    let text = error.to_string();
    // DuckDB's JSON reader suggests options that SantaQL does not expose.
    let message = text
        .split_once("\nTry setting '")
        .map_or(text.as_str(), |(message, _)| message);
    Error(format!("DuckDB: {message}"))
}

// Check a parsed decimal spelling without first rounding it through binary Float.
fn decimal_text_fits(text: &str) -> bool {
    let text = text.trim_start_matches('-');
    let (mantissa, exponent) = text.split_once(['e', 'E']).unwrap_or((text, "0"));
    let digits = mantissa.replace('.', "");
    let first = digits.len() - digits.trim_start_matches('0').len();
    let last = digits.trim_end_matches('0').len();
    if last == 0 {
        return true;
    }
    let Ok(exponent) = exponent.parse::<i64>() else {
        return false;
    };
    let point = mantissa.find('.').unwrap_or(mantissa.len()) as i128 + i128::from(exponent);
    point - first as i128 <= 29 && last as i128 - point <= 9
}

fn literal_glob(path: &str) -> String {
    let mut output = String::new();
    for ch in path.chars() {
        match ch {
            '[' => output.push_str("[[]"),
            '*' => output.push_str("[*]"),
            '?' => output.push_str("[?]"),
            _ => output.push(ch),
        }
    }
    output
}

fn arrow_field(field: &duckdb::arrow::datatypes::Field) -> Result<Field> {
    Ok(Field::new(
        field.name(),
        arrow_type(field.data_type())
            .map_err(|error| Error(format!("field {:?}: {error}", field.name())))?,
    ))
}

fn arrow_type(ty: &DataType) -> Result<Type> {
    use DataType::*;
    let kind = match ty {
        Null => Kind::Null,
        Boolean => Kind::Boolean,
        Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 => Kind::Integer,
        Float16 | Float32 | Float64 => Kind::Float,
        Decimal128(..) | Decimal256(..) => Kind::Decimal,
        Utf8 | LargeUtf8 | Utf8View => Kind::String,
        Date32 | Date64 => Kind::Date,
        Timestamp(_, Some(_)) => Kind::TimestampTz,
        Timestamp(unit, None) => Kind::Timestamp(match unit {
            TimeUnit::Second => TimestampPrecision::Seconds,
            TimeUnit::Millisecond => TimestampPrecision::Milliseconds,
            TimeUnit::Microsecond => TimestampPrecision::Microseconds,
            TimeUnit::Nanosecond => TimestampPrecision::Nanoseconds,
        }),
        List(item)
        | ListView(item)
        | LargeList(item)
        | LargeListView(item)
        | FixedSizeList(item, _) => {
            return Ok(Type::list(arrow_type(item.data_type())?, true));
        }
        Struct(fields) => Kind::Object(
            fields
                .iter()
                .map(|field| arrow_field(field))
                .collect::<Result<_>>()?,
        ),
        _ => return error(format!("unsupported file data type {ty}")),
    };
    Ok(Type::new(kind, true))
}

fn contains_narrow_float(ty: &DataType) -> bool {
    use DataType::*;
    match ty {
        Float16 | Float32 => true,
        List(item)
        | ListView(item)
        | LargeList(item)
        | LargeListView(item)
        | FixedSizeList(item, _) => contains_narrow_float(item.data_type()),
        Struct(fields) => fields
            .iter()
            .any(|field| contains_narrow_float(field.data_type())),
        _ => false,
    }
}

fn total_parquet_cast(ty: &DataType) -> bool {
    use DataType::*;
    match ty {
        Null
        | Boolean
        | Int8
        | Int16
        | Int32
        | Int64
        | UInt8
        | UInt16
        | UInt32
        | Float16
        | Float32
        | Float64
        | Utf8
        | Utf8View
        | LargeUtf8
        | Date32
        | Timestamp(_, None)
        | Timestamp(TimeUnit::Microsecond, Some(_)) => true,
        Decimal128(precision, scale) | Decimal256(precision, scale) => {
            // Both sides of the decimal point must fit DECIMAL(38,9).
            (0..=9).contains(scale) && i16::from(*precision) - i16::from(*scale) <= 29
        }
        List(item)
        | ListView(item)
        | LargeList(item)
        | LargeListView(item)
        | FixedSizeList(item, _) => total_parquet_cast(item.data_type()),
        Struct(fields) => {
            !fields.is_empty()
                && fields
                    .iter()
                    .all(|field| total_parquet_cast(field.data_type()))
        }
        _ => false,
    }
}

fn validate_schema(schema: &[Field]) -> Result<()> {
    if schema.is_empty() {
        return error("DuckDB requires at least one field in a record");
    }
    let mut names = BTreeSet::new();
    for field in schema {
        if field.name.is_empty() || field.name.contains('\0') {
            return error(format!("unsupported DuckDB field name {:?}", field.name));
        }
        if !names.insert(field.name.to_ascii_lowercase()) {
            return error(format!(
                "DuckDB cannot represent case-colliding fields such as {:?}",
                field.name
            ));
        }
        validate_type(&field.ty)?;
    }
    Ok(())
}

fn validate_type(ty: &Type) -> Result<()> {
    match &ty.kind {
        Kind::Object(fields) if !fields.is_empty() => validate_schema(fields),
        Kind::List(element) => validate_type(element),
        _ => Ok(()),
    }
}

fn validate_plan<'a>(plan: &'a Plan, named: &mut BTreeSet<&'a str>) -> Result<()> {
    use crate::plan::Relation::*;
    validate_schema(&plan.schema)?;
    match &plan.node {
        Scan(_) => Ok(()),
        Named { name, input } if named.insert(name) => validate_plan(input, named),
        Named { .. } => Ok(()),
        Filter { input, .. }
        | Project { input, .. }
        | Expand { input, .. }
        | Aggregate { input, .. }
        | Distinct(input)
        | Order { input, .. }
        | Limit { input, .. } => validate_plan(input, named),
        Join { left, right, .. } => {
            validate_plan(left, named)?;
            validate_plan(right, named)
        }
    }
}
