use std::{
    env, fs,
    io::{self, Read},
    path::PathBuf,
    process::ExitCode,
};

use santaql::{Error, Result, duckdb_backend::Database};

const USAGE: &str = "Usage: santaql [--data DIRECTORY] [--plan | --sql] QUERY_FILE
       santaql [--data DIRECTORY] [--plan | --sql] --query QUERY

A file stem is the relation name. Reads CSV, JSON, JSONL, and Parquet.
Use - as QUERY_FILE to read from standard input. Results are a JSON array.
";

enum Output {
    Rows,
    Plan,
    Sql,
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
    let mut data = PathBuf::from(".");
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
                data = PathBuf::from(
                    args.next()
                        .ok_or_else(|| Error("missing directory after --data".into()))?,
                )
            }
            "--plan" | "--sql" => {
                if !matches!(output, Output::Rows) {
                    return Err(Error("choose exactly one output mode".into()));
                }
                output = if argument == "--plan" {
                    Output::Plan
                } else {
                    Output::Sql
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
            path => {
                if input.replace(Input::File(PathBuf::from(path))).is_some() {
                    return Err(Error("provide one query".into()));
                }
            }
        }
    }
    let query = match input.ok_or_else(|| Error(format!("provide a query\n{USAGE}")))? {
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
    let database = Database::open_folder(data)?;
    let plan = database.plan(&query)?;
    match output {
        Output::Rows => {
            let rows = database.execute(&plan)?;
            let stdout = io::stdout();
            let mut output = stdout.lock();
            serde_json::to_writer_pretty(&mut output, &rows)
                .map_err(|error| Error(error.to_string()))?;
            use std::io::Write;
            writeln!(output).map_err(|error| Error(error.to_string()))?;
        }
        Output::Plan => print!("{plan}"),
        Output::Sql => println!("{}", database.sql_script(&plan)?),
    }
    Ok(())
}
