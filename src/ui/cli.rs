use std::{
    env, fs,
    io::{self, IsTerminal, Read, Write},
    path::PathBuf,
};

use santaql::{
    Error, Result,
    duckdb_backend::Database,
    plan::{Plan, Relation},
};

use super::schema::write_catalog;

const USAGE: &str = "Usage: santaql DATA_DIRECTORY QUERY_FILE
       santaql DATA_DIRECTORY -q QUERY
       santaql [DATA_DIRECTORY | --data DIRECTORY] --scan
       santaql [--data DIRECTORY] [--plan | --sql] QUERY_FILE
       santaql [--data DIRECTORY] [--plan | --sql] --query QUERY

A file stem is the relation name. Reads CSV, JSON, JSONL, and Parquet.
Use - as QUERY_FILE to read from standard input. Results are a JSON array.
Use --plan to print the logical plan and result schema.
Use --scan to print the schemas of the relations in the data directory.
Use --sample-size ROWS to sample input when inferring CSV and JSON schemas.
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

pub(super) fn run() -> Result<()> {
    let mut args = env::args().skip(1);
    let mut data = None;
    let mut paths = Vec::new();
    let mut output = Output::Rows;
    let mut input = None;
    let mut sample = None;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--help" | "-h" => {
                #[cfg(feature = "tui")]
                println!(
                    "Open the workspace in a terminal with santaql or santaql DATA_PATH.\n+                     A data file or directory is loaded at startup.\n"
                );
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
            "--sample-size" => {
                let rows = args
                    .next()
                    .ok_or_else(|| Error("missing row count after --sample-size".into()))?;
                sample = Some(rows.parse().map_err(|_| {
                    Error("--sample-size requires a positive integer row count".into())
                })?);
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
        let (database, warnings) = Database::open_folder_skipping_unsupported(folder, sample)?;
        write_warnings(&warnings, None);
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
    let folder = data.unwrap_or_else(|| PathBuf::from("."));
    let (database, warnings) = Database::open_folder_skipping_unsupported(folder, sample)?;
    let plan = database.plan(&query);
    write_warnings(&warnings, plan.as_ref().err());
    let plan = plan?;
    match output {
        Output::Rows => {
            if !matches!(plan.node, Relation::Order { .. }) && has_intermediate_order(&plan) {
                eprintln!(
                    "santaql: warning: an intermediate order by does not guarantee result order"
                );
            }
            let (json, _) = database.execute_json(&plan)?;
            write_terminal_output(GREEN, |out| writeln!(out, "{json}"))?;
        }
        Output::Plan => write_terminal_output(BLUE, |out| write!(out, "{plan:#}"))?,
        Output::Sql => {
            let sql = database.sql_script(&plan)?;
            write_terminal_output("", |out| writeln!(out, "{sql}"))?;
        }
        Output::Scan => unreachable!("scan is handled before loading a query"),
    }
    Ok(())
}

fn has_intermediate_order(plan: &Plan) -> bool {
    match &plan.node {
        Relation::Order { .. } => true,
        Relation::Join { left, right, .. } => {
            has_intermediate_order(left) || has_intermediate_order(right)
        }
        Relation::Project { input, .. }
        | Relation::Filter { input, .. }
        | Relation::Expand { input, .. }
        | Relation::Aggregate { input, .. }
        | Relation::Distinct(input)
        | Relation::Limit { input, .. } => has_intermediate_order(input),
        Relation::Named { input, .. } => has_intermediate_order(input),
        Relation::Scan(_) => false,
    }
}

/// Report skipped files, except one that is about to be reported as the error.
fn write_warnings(warnings: &[Error], failure: Option<&Error>) {
    for warning in warnings {
        if failure.is_none_or(|failure| failure.0 != warning.0) {
            eprintln!("santaql: warning: skipped {warning}");
        }
    }
}

fn write_terminal_output(
    color: &str,
    write_body: impl FnOnce(&mut io::StdoutLock<'_>) -> io::Result<()>,
) -> Result<()> {
    let stdout = io::stdout();
    let use_color = !color.is_empty()
        && stdout.is_terminal()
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
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(|error| Error(error.to_string())),
    }
}
