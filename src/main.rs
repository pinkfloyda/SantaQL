mod ui;

fn main() -> std::process::ExitCode {
    match ui::run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("santaql: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
