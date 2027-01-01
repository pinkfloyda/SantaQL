use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::AtomicBool,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use santaql::{Error, Result, duckdb_backend::Database, plan::Catalog};

#[derive(Default)]
pub(super) struct Sources {
    pub schemas: Catalog,
    pub paths: BTreeMap<String, PathBuf>,
}

pub(super) enum Job {
    Load(PathBuf),
    Query(String, Arc<AtomicBool>),
}

pub(super) enum Update {
    Scanning(PathBuf),
    Loaded(Sources, String),
    Results(Result<QueryResults>),
}

pub(super) struct QueryResults {
    /// Sources whose files changed after they were loaded.
    pub changed: Vec<String>,
    pub json: String,
    pub rows: usize,
    pub elapsed: Duration,
}

pub(super) fn start() -> Result<(Sender<Job>, Receiver<Update>, Arc<duckdb::InterruptHandle>)> {
    let (jobs, requests) = mpsc::channel();
    let (updates, responses) = mpsc::channel();
    let (ready, started) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("santaql-session".into())
        .spawn(move || {
            let mut session = match Database::new() {
                Ok(database) => Session {
                    database,
                    paths: BTreeMap::new(),
                },
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return;
                }
            };
            if ready.send(Ok(session.database.interrupt_handle())).is_err() {
                return;
            }

            for job in requests {
                let update = match job {
                    Job::Load(path) => {
                        let report = session.load(&path, |file| {
                            let _ = updates.send(Update::Scanning(file.to_owned()));
                        });
                        Update::Loaded(
                            Sources {
                                schemas: session.database.catalog().clone(),
                                paths: session.paths.clone(),
                            },
                            report,
                        )
                    }
                    Job::Query(query, cancelled) => {
                        Update::Results(session.query_with_cancel(&query, &cancelled))
                    }
                };
                if updates.send(update).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| Error(error.to_string()))?;
    let interrupt = started.recv().map_err(|error| Error(error.to_string()))??;
    Ok((jobs, responses, interrupt))
}

struct Session {
    database: Database,
    paths: BTreeMap<String, PathBuf>,
}

impl Session {
    fn load(&mut self, path: &Path, mut scanning: impl FnMut(&Path)) -> String {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => return format!("{}: {error}", path.display()),
        };
        if metadata.is_dir() {
            let entries = match fs::read_dir(path) {
                Ok(entries) => entries,
                Err(error) => return format!("{}: {error}", path.display()),
            };
            let mut files = Vec::new();
            let mut report = Vec::new();
            for entry in entries {
                match entry {
                    Ok(entry) if is_source_name(&entry.path()) => files.push(entry.path()),
                    Ok(_) => {}
                    Err(error) => report.push(format!("{}: {error}", path.display())),
                }
            }
            files.sort();
            for file in files {
                match fs::metadata(&file) {
                    Ok(metadata) if metadata.is_file() => {
                        scanning(&file);
                        report.push(self.load_file(&file));
                    }
                    Ok(_) => {}
                    Err(error) => report.push(format!("{}: {error}", file.display())),
                }
            }
            if report.is_empty() {
                return format!("No supported data files in {}", path.display());
            }
            report.join("\n")
        } else if metadata.is_file() {
            if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(".schema.json"))
            {
                return format!(
                    "{} is a schema sidecar. Load its data file.",
                    path.display()
                );
            }
            scanning(path);
            self.load_file(path)
        } else {
            format!("{} is not a regular file or directory", path.display())
        }
    }

    fn load_file(&mut self, path: &Path) -> String {
        let full_path = match path.canonicalize() {
            Ok(path) => path,
            Err(error) => return format!("{}: {error}", path.display()),
        };
        if let Some((name, _)) = self.paths.iter().find(|(_, source)| **source == full_path) {
            let path = full_path.display();
            return match self.database.reload_sampled_file(name) {
                Ok(true) => format!("Reloaded {name} ({path})"),
                Ok(false) => format!("Already loaded {name} ({path})"),
                Err(error) => {
                    format!("Could not reload {name}. Its earlier columns stay in use.\n{error}")
                }
            };
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            return format!("File name must be valid UTF-8: {}", path.display());
        };
        let mut name = stem.to_owned();
        for suffix in 2.. {
            if !self.paths.contains_key(&name) {
                break;
            }
            name = format!("{stem}_{suffix}");
        }
        match self.database.register_sampled_file(&name, path) {
            Ok(()) => {
                let message = format!("Loaded {name} ({})", full_path.display());
                self.paths.insert(name, full_path);
                message
            }
            Err(error) => format!("Could not load {}\n{error}", path.display()),
        }
    }

    #[cfg(test)]
    fn query(&self, draft: &str) -> Result<QueryResults> {
        self.query_with_cancel(draft, &AtomicBool::new(false))
    }

    fn query_with_cancel(&self, draft: &str, cancelled: &AtomicBool) -> Result<QueryResults> {
        let started = Instant::now();
        let plan = self.database.plan(draft)?;
        let (json, rows) = self.database.execute_json_cancellable(&plan, cancelled)?;
        Ok(QueryResults {
            changed: self.database.changed_sources(draft)?,
            json,
            rows,
            elapsed: started.elapsed(),
        })
    }
}

fn is_source_name(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    !name.starts_with('.') && is_data_file(path)
}

pub(super) fn is_data_file(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    !name.ends_with(".schema.json")
        && path.extension().is_some_and(|extension| {
            matches!(
                extension.to_string_lossy().to_ascii_lowercase().as_str(),
                "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "parquet" | "pq"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path =
                std::env::temp_dir().join(format!("santaql-tui-{}-{stamp}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn loading_samples_json_arrays_and_jsonl_without_limiting_query_rows() {
        let temp = TempDir::new();
        let early = r#"{"id":1}"#;
        let late = r#"{"id":2,"late":true}"#;
        let rows = [vec![early; 2048], vec![late]].concat();
        let mut session = Session {
            database: Database::new().unwrap(),
            paths: BTreeMap::new(),
        };
        for (name, filename, contents) in [
            ("Array", "Array.json", format!("[{}]", rows.join(","))),
            ("Lines", "Lines.jsonl", rows.join("\n")),
        ] {
            let path = temp.0.join(filename);
            fs::write(&path, contents).unwrap();
            assert!(session.load_file(&path).starts_with("Loaded"));
            assert_eq!(session.database.catalog()[name].len(), 1);
            assert_eq!(
                session.query(&format!("{name} {{ id }}")).unwrap().rows,
                rows.len()
            );
            let mut full = Database::new().unwrap();
            full.register_file(name, &path).unwrap();
            assert_eq!(full.catalog()[name].len(), 2);
        }
    }

    #[test]
    fn loading_csv_samples_schema_but_queries_the_entire_file() {
        let temp = TempDir::new();
        let path = temp.0.join("Values.csv");
        fs::write(&path, format!("units\n{}", "1\n".repeat(3000))).unwrap();
        let mut session = Session {
            database: Database::new().unwrap(),
            paths: BTreeMap::new(),
        };
        assert!(session.load_file(&path).starts_with("Loaded"));
        let query = "Values | stats { units: sum(units) }";
        let plan = session.database.plan(query).unwrap();
        assert!(
            session
                .database
                .sql(&plan)
                .unwrap()
                .contains("auto_detect = false")
        );
        let rows: serde_json::Value =
            serde_json::from_str(&session.query(query).unwrap().json).unwrap();
        assert_eq!(rows, serde_json::json!([{"units": 3000}]));
    }

    #[test]
    fn workspace_keeps_the_cause_of_an_incompatible_json_source() {
        let temp = TempDir::new();
        fs::write(temp.0.join("Good.csv"), "id\n00501\n").unwrap();
        fs::write(temp.0.join("Bad.json"), r#"[{"x":1},{"x":"abc"}]"#).unwrap();
        let mut session = Session {
            database: Database::new().unwrap(),
            paths: BTreeMap::new(),
        };
        let report = session.load(&temp.0, |_| {});
        assert!(
            report.contains("Loaded Good") && report.contains("incompatible JSON types"),
            "{report}"
        );
        let rows: serde_json::Value =
            serde_json::from_str(&session.query("Good").unwrap().json).unwrap();
        assert_eq!(rows, serde_json::json!([{"id":"00501"}]));
        for query in ["Bad", "Good | join Bad [b] on b.x == 1"] {
            let error = session.query(query).err().unwrap().to_string();
            assert!(
                error.contains("Bad.json") && error.contains("incompatible JSON types"),
                "{error}"
            );
        }
        fs::write(temp.0.join("Bad.json"), r#"[{"x":1}]"#).unwrap();
        assert!(
            session
                .load_file(&temp.0.join("Bad.json"))
                .starts_with("Loaded Bad")
        );
        assert_eq!(session.query("Bad").unwrap().rows, 1);
    }

    #[test]
    fn loading_a_changed_file_again_refreshes_its_columns() {
        let temp = TempDir::new();
        let path = temp.0.join("A.csv");
        fs::write(&path, "id\n1\n").unwrap();
        let mut session = Session {
            database: Database::new().unwrap(),
            paths: BTreeMap::new(),
        };
        assert!(session.load_file(&path).starts_with("Loaded A"));
        assert!(session.load_file(&path).starts_with("Already loaded A"));
        assert!(session.query("A").unwrap().changed.is_empty());

        fs::write(&path, "id,w\n1,5\n2,6\n").unwrap();
        assert_eq!(session.query("A").unwrap().changed, ["A"]);
        assert!(session.load_file(&path).starts_with("Reloaded A"));
        assert_eq!(session.query("A | filter w == 6").unwrap().rows, 1);
        assert!(session.query("A").unwrap().changed.is_empty());

        // A broken replacement reports its error and keeps the columns.
        fs::write(&path, "id,w\n1,5,7\n").unwrap();
        let report = session.load_file(&path);
        assert!(
            report.starts_with("Could not reload A") && report.contains("found 3"),
            "{report}"
        );
        assert!(session.database.catalog().contains_key("A"));
        fs::write(&path, "id,w\n9,9\n").unwrap();
        fs::write(temp.0.join("A.schema.json"), r#"{"w":"String"}"#).unwrap();
        assert!(session.load_file(&path).starts_with("Reloaded A"));
        assert_eq!(session.query("A | filter w == '9'").unwrap().rows, 1);
    }

    #[test]
    fn files_keep_their_names_across_loads_even_when_one_fails() {
        let (jobs, responses, _) = start().unwrap();
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/travel/hotels/quickstart/data");
        let load = |path: PathBuf| {
            jobs.send(Job::Load(path)).unwrap();
            loop {
                if let Update::Loaded(sources, report) = responses.recv().unwrap() {
                    return (sources, report);
                }
            }
        };
        let (sources, report) = load(path.clone());
        assert_eq!(sources.schemas.len(), 2, "{report}");
        assert!(sources.paths["Hotel"].is_absolute());
        let (sources, report) = load(path.join("./Hotel.json"));
        assert_eq!(sources.schemas.len(), 2);
        assert!(report.contains("Already loaded Hotel"));

        let temp = TempDir::new();
        fs::copy(path.join("Hotel.json"), temp.0.as_path().join("Hotel.json")).unwrap();
        fs::copy(
            path.join("Hotel.json"),
            temp.0.as_path().join("Hotel_2.json"),
        )
        .unwrap();
        fs::write(temp.0.as_path().join("Bad.json"), "invalid json").unwrap();
        let (sources, report) = load(temp.0.as_path().to_owned());
        assert!(report.contains("Could not load"));
        assert!(sources.schemas.contains_key("Hotel_2"));
        assert!(sources.schemas.contains_key("Hotel_2_2"));
        assert!(!sources.schemas.contains_key("Bad"));

        jobs.send(Job::Query("Hotel_2 { name }".into(), Arc::default()))
            .unwrap();
        let Update::Results(result) = responses.recv().unwrap() else {
            panic!("expected query results");
        };
        assert!(result.unwrap().json.contains("Hotel"));
    }
}
