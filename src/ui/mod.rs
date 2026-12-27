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
        };

        if env::args_os().len() == 1
            && io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && !env::var_os("TERM").is_some_and(|term| term == "dumb")
        {
            return tui::run();
        }
    }
    cli::run()
}
