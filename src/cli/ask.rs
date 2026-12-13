//! Prompts on the terminal. Without a terminal every question refuses, so an agent or script never
//! hangs on a hidden question and never has an answer guessed for it.

use std::io::{BufRead, IsTerminal, Write};

use pirateface::prompt::{Ask, NoTerminal, Yes};
use pirateface::{Error, Result};

pub struct Terminal;

impl Ask for Terminal {
    fn yes(&self) -> bool {
        false
    }

    fn line(&self, prompt: &str, hidden: bool) -> Result<String> {
        if hidden {
            // Echo cannot be turned off without a terminal crate; a key typed in the clear would sit
            // in the scrollback, so it is taken from the environment instead.
            return Err(Error::Refused(
                "set PIRATEFACE_KEY to your key (from your Pirate Face settings page) and rerun"
                    .into(),
            ));
        }
        print!("{prompt}");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().lock().read_line(&mut answer)? == 0 {
            return Err(Error::Refused("no answer (end of input)".into()));
        }
        Ok(answer.trim().to_owned())
    }
}

/// The prompter for a command: `-y`, an interactive terminal, or neither.
pub fn for_flags(yes: bool) -> Box<dyn Ask> {
    if yes {
        Box::new(Yes)
    } else if std::io::stdin().is_terminal() {
        Box::new(Terminal)
    } else {
        Box::new(NoTerminal)
    }
}

/// A library error as the command's exit: 75 for a rate limit (scripts looping over models stop),
/// a one-line message otherwise.
pub fn exit_for(e: anyhow::Error) -> anyhow::Result<std::process::ExitCode> {
    match e.downcast_ref::<Error>() {
        Some(Error::RateLimited(m)) => {
            eprintln!("error: {m}");
            Ok(std::process::ExitCode::from(75))
        }
        _ => Err(e),
    }
}
