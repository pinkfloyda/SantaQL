use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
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
    Query(String),
}

pub(super) enum Update {
    Scanning(PathBuf),
    Loaded(Sources, String),
    Results(Result<QueryResults>),
}

pub(super) struct QueryResults {
    pub json: String,
    pub rows: usize,
    pub elapsed: Duration,
}

pub(super) fn start() -> Result<(Sender<Job>, Receiver<Update>)> {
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
            if ready.send(Ok(())).is_err() {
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
                    Job::Query(query) => Update::Results(session.query(&query)),
                };
                if updates.send(update).is_err() {
                    break;
                }
            }
        })
        .map_err(|error| Error(error.to_string()))?;
    started.recv().map_err(|error| Error(error.to_string()))??;
    Ok((jobs, responses))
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
            return format!("Already loaded {name} ({})", full_path.display());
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
        match self.database.register_file(&name, path) {
            Ok(()) => {
                let message = format!("Loaded {name} ({})", full_path.display());
                self.paths.insert(name, full_path);
                message
            }
            Err(error) => format!("Could not load {}\n{error}", path.display()),
        }
    }

    fn query(&self, draft: &str) -> Result<QueryResults> {
        let started = Instant::now();
        let rows = self.database.run(draft)?;
        let json = serde_json::to_string_pretty(&rows).map_err(|error| Error(error.to_string()))?;
        Ok(QueryResults {
            json,
            rows: rows.len(),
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
                "csv" | "json" | "jsonl" | "ndjson" | "parquet" | "pq"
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
    fn files_keep_their_names_across_loads_even_when_one_fails() {
        let (jobs, responses) = start().unwrap();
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

        jobs.send(Job::Query("Hotel_2 { name }".into())).unwrap();
        let Update::Results(result) = responses.recv().unwrap() else {
            panic!("expected query results");
        };
        assert!(result.unwrap().json.contains("Hotel"));
    }
}
