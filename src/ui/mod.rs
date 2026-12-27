mod cli;
mod schema;
#[cfg(feature = "tui")]
mod tui;

pub fn run() -> santaql::Result<()> {
    #[cfg(feature = "tui")]
    {
        use std::{
            env,
            io::{self, IsTerminal},
            path::PathBuf,
        };

        if io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && !env::var_os("TERM").is_some_and(|term| term == "dumb")
        {
            let mut args = env::args_os().skip(1);
            match (args.next(), args.next()) {
                (None, None) => return tui::run(None),
                (Some(argument), None) if !argument.as_encoded_bytes().starts_with(b"-") => {
                    let path = PathBuf::from(argument);
                    if tui::is_data_path(&path) {
                        return tui::run(Some(path));
                    }
                }
                _ => {}
            }
        }
    }
    cli::run()
}
