//! Questions seed, submit and restore ask. The library never reads a terminal itself: the caller passes
//! an [`Ask`]. `-y` maps to [`Yes`], which answers every confirmation and refuses anything else.

use crate::error::{Error, Result};

pub trait Ask: Send + Sync {
    /// True when `-y` was given: confirmations pass without a question.
    fn yes(&self) -> bool;
    /// One line of input, trimmed. `hidden`: do not echo (a key).
    fn line(&self, prompt: &str, hidden: bool) -> Result<String>;

    /// A confirmation that needs the typed word `yes` (always passes under `-y`).
    fn confirm(&self, prompt: &str) -> Result<bool> {
        if self.yes() {
            return Ok(true);
        }
        Ok(self.line(prompt, false)? == "yes")
    }
}

/// `-y`: confirmations pass, anything that needs a real answer refuses (nothing guessed for the user).
pub struct Yes;

impl Ask for Yes {
    fn yes(&self) -> bool {
        true
    }

    fn line(&self, prompt: &str, _: bool) -> Result<String> {
        Err(Error::Refused(format!(
            "needs an answer to {:?}; rerun without -y",
            prompt.trim()
        )))
    }
}

/// No terminal and no `-y`: every question refuses.
pub struct NoTerminal;

impl Ask for NoTerminal {
    fn yes(&self) -> bool {
        false
    }

    fn line(&self, _: &str, _: bool) -> Result<String> {
        Err(Error::Refused(
            "no terminal for prompts (agents: pass -y with the user's OK)".into(),
        ))
    }
}
