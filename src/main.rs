use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::PathBuf,
    process::ExitCode,
};

use santaql::{
    Error, Result,
    duckdb_backend::Database,
    plan::{Catalog, Field, Kind, Type, display_name},
};

const USAGE: &str = "Usage: santaql DATA_DIRECTORY QUERY_FILE
       santaql DATA_DIRECTORY -q QUERY
       santaql [DATA_DIRECTORY | --data DIRECTORY] --scan
       santaql [--data DIRECTORY] [--plan | --sql] QUERY_FILE
       santaql [--data DIRECTORY] [--plan | --sql] --query QUERY

A file stem is the relation name. Reads CSV, JSON, JSONL, and Parquet.
Use - as QUERY_FILE to read from standard input. Results are a JSON array.
Use --plan to print the logical plan and result schema.
Use --scan to print the schemas of the relations in the data directory.
Set NO_COLOR=1 to disable terminal colors.
";

const GREEN: &str = "\x1b[32m";
const BLUE: &str = "\x1b[94m";
const RESET_COLOR: &str = "\x1b[0m";

enum Output {
    Rows,
    Plan,
    Sql,
    Scan,
}

enum Input {
    Inline(String),
    File(PathBuf),
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("santaql: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let mut data = None;
    let mut paths = Vec::new();
    let mut output = Output::Rows;
    let mut input = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--help" | "-h" => {
                print!("{USAGE}");
                return Ok(());
            }
            "--version" | "-V" => {
                println!("santaql {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--data" | "-d" => {
                data =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        Error("missing directory after --data".into())
                    })?));
            }
            "--plan" | "--sql" | "--scan" => {
                if !matches!(output, Output::Rows) {
                    return Err(Error("choose exactly one output mode".into()));
                }
                output = match argument.as_str() {
                    "--plan" => Output::Plan,
                    "--sql" => Output::Sql,
                    _ => Output::Scan,
                };
            }
            "--query" | "-q" => {
                let query = args
                    .next()
                    .ok_or_else(|| Error("missing query after --query".into()))?;
                if input.replace(Input::Inline(query)).is_some() {
                    return Err(Error("provide one query".into()));
                }
            }
            option if option.starts_with('-') && option != "-" => {
                return Err(Error(format!("unknown option {option:?}; use --help")));
            }
            path => paths.push(PathBuf::from(path)),
        }
    }
    if matches!(output, Output::Scan) {
        let folder = match (data, paths.as_slice(), input) {
            (folder, [], None) => folder.unwrap_or_else(|| PathBuf::from(".")),
            (None, [directory], None) if directory.as_os_str() != "-" => directory.clone(),
            _ => {
                return Err(Error(
                    "--scan takes only a data directory and no query".into(),
                ));
            }
        };
        let database = Database::open_folder(folder)?;
        return write_terminal_output(BLUE, |out| write_catalog(out, database.catalog()));
    }
    let input = match (input, paths.as_slice()) {
        (Some(input), []) => input,
        (Some(input), [directory]) if data.is_none() => {
            data = Some(directory.clone());
            input
        }
        (None, [query]) => Input::File(query.clone()),
        (None, [directory, query]) if data.is_none() => {
            data = Some(directory.clone());
            Input::File(query.clone())
        }
        (None, []) => return Err(Error(format!("provide a query\n{USAGE}"))),
        _ => {
            return Err(Error(format!(
                "provide a single query and at most one data directory\n{USAGE}"
            )));
        }
    };
    let query = match input {
        Input::Inline(query) => query,
        Input::File(path) if path.as_os_str() == "-" => {
            let mut query = String::new();
            io::stdin()
                .read_to_string(&mut query)
                .map_err(|error| Error(format!("stdin: {error}")))?;
            query
        }
        Input::File(path) => fs::read_to_string(&path)
            .map_err(|error| Error(format!("{}: {error}", path.display())))?,
    };
    let database = Database::open_folder(data.unwrap_or_else(|| PathBuf::from(".")))?;
    let plan = database.plan(&query)?;
    match output {
        Output::Rows => {
            let rows = database.execute(&plan)?;
            write_terminal_output(GREEN, |out| {
                serde_json::to_writer_pretty(&mut *out, &rows).map_err(io::Error::other)?;
                writeln!(out)
            })?;
        }
        Output::Plan => write_terminal_output(BLUE, |out| write!(out, "{plan:#}"))?,
        Output::Sql => println!("{}", database.sql_script(&plan)?),
        Output::Scan => unreachable!("scan is handled before loading a query"),
    }
    Ok(())
}

fn write_terminal_output(
    color: &str,
    write_body: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) -> Result<()> {
    let stdout = io::stdout();
    let use_color = stdout.is_terminal()
        && env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && !env::var_os("TERM").is_some_and(|term| term == "dumb");
    let mut out = stdout.lock();
    let result = if use_color {
        out.write_all(color.as_bytes()).and_then(|()| {
            let body = write_body(&mut out);
            let reset = out.write_all(RESET_COLOR.as_bytes());
            body.and(reset)
        })
    } else {
        write_body(&mut out)
    };
    result.map_err(|error| Error(error.to_string()))
}

fn write_catalog(out: &mut impl Write, catalog: &Catalog) -> io::Result<()> {
    for (index, (name, fields)) in catalog.iter().enumerate() {
        if index > 0 {
            writeln!(out)?;
        }
        write!(out, "{}: Bag<", display_name(name))?;
        write_schema_object(out, fields, 0)?;
        writeln!(out, ">")?;
    }
    Ok(())
}

fn write_schema_object(out: &mut impl Write, fields: &[Field], indent: usize) -> io::Result<()> {
    if fields.is_empty() {
        return write!(out, "{{}}");
    }
    writeln!(out, "{{")?;
    for field in fields {
        write!(
            out,
            "{:width$}{}: ",
            "",
            display_name(&field.name),
            width = indent + 2
        )?;
        write_schema_type(out, &field.ty.kind, indent + 2)?;
        writeln!(out)?;
    }
    write!(out, "{:indent$}}}", "")
}

fn write_schema_type(out: &mut impl Write, kind: &Kind, indent: usize) -> io::Result<()> {
    match kind {
        Kind::Object(fields) => write_schema_object(out, fields, indent),
        Kind::List(element) => {
            write!(out, "List<")?;
            write_schema_type(out, &element.kind, indent)?;
            write!(out, ">")
        }
        _ => write!(out, "{:#}", Type::new(kind.clone(), false)),
    }
}
