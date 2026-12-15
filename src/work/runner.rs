//! The loop: take a job, build it, submit it, pause as the outcome says. --once takes one job and exits.

use super::errors::WorkError;
use super::job::Job;
use super::jobs::{Polled, resume_once, work_once};
use super::{Ctx, Opts, Sleeper, site, state};
use crate::error::{Error, Result};

/// The first pause after a failed poll or job; doubles to the cap.
pub const WORK_BACKOFF_MIN: u64 = 30;
/// The cap for a failed poll or job (a lease the account still holds waits longer).
pub const WORK_BACKOFF_MAX: u64 = 300;
/// The site drops a lease after 10 minutes without a renewal. Waiting past that in one go, sending
/// nothing, is the only pause that surely clears a lease this lane cannot release.
pub const LEASE_HELD_PAUSE: u64 = 660;

/// The pause both failure arms share: a site answer resets it, a failure doubles it up to the cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff(pub u64);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(WORK_BACKOFF_MIN)
    }
}

impl Backoff {
    fn reset(self) -> Self {
        Backoff::default()
    }

    fn escalate(self) -> Self {
        Backoff((self.0 * 2).min(WORK_BACKOFF_MAX))
    }
}

/// What the loop does after one poll.
struct Outcome {
    pending: Option<Job>,
    backoff: Backoff,
    message: Option<String>,
    stderr: bool,
    sleep: Option<u64>,
    /// Some(code): leave the loop with it.
    exit: Option<u8>,
}

impl Outcome {
    fn retry(pending: Option<Job>, backoff: Backoff) -> Self {
        Outcome {
            pending,
            backoff,
            message: None,
            stderr: false,
            sleep: None,
            exit: None,
        }
    }

    fn exit(code: u8) -> Self {
        Outcome {
            exit: Some(code),
            ..Outcome::retry(None, Backoff::default())
        }
    }

    fn say(mut self, message: String, stderr: bool, sleep: Option<u64>) -> Self {
        (self.message, self.stderr, self.sleep) = (Some(message), stderr, sleep);
        self
    }
}

/// Renew a saved lease before a pause, best effort: unanswered, the resume renews or drops it.
async fn keep_lease(ctx: &Ctx, lease_id: &str) {
    let _ = site::renew(
        &ctx.site,
        &ctx.key,
        lease_id,
        None,
        ctx.lane.name.as_deref(),
    )
    .await;
}

/// A message that ends the run (the CLI prints it after "error: " and exits 1).
fn fatal(message: String) -> Error {
    Error::Refused(message)
}

/// One poll, turned into the next verdict. Ends the run with an error on the paths that stop it.
async fn step(ctx: &Ctx, opts: &Opts, pending: Option<Job>, backoff: Backoff) -> Result<Outcome> {
    let polled = match pending {
        Some(saved) => match resume_once(ctx, opts, saved).await {
            // The site answered, so it is not unreachable: this saved lease cannot be kept. Reset the
            // pause before asking for the next job.
            Ok(Polled::Nothing) => return Ok(Outcome::retry(None, backoff.reset())),
            other => other,
        },
        None => work_once(ctx, opts).await,
    };
    let polled = match polled {
        Ok(p) => p,
        Err(WorkError::LeaseHeld(e)) => {
            if opts.once {
                return Err(fatal(e));
            }
            // A poll may count as activity, so polling inside the lapse could hold the lease open forever.
            let msg = format!("error: {e}. Asking again in {LEASE_HELD_PAUSE} s.");
            return Ok(Outcome::retry(None, backoff.reset()).say(
                msg,
                true,
                Some(LEASE_HELD_PAUSE),
            ));
        }
        Err(e @ (WorkError::Unreachable(_) | WorkError::Oversize(_))) => {
            let pending = state::load(&ctx.lane).map_err(fatal)?;
            if opts.once {
                return Err(fatal(e.to_string()));
            }
            let mut msg = format!("error: {e}. Checking again in {} s.", backoff.0);
            // The heartbeat stops once the proofs are in, so a slow failed submission (up to 330 s)
            // plus the pause (up to 300 s) can pass the site's 10-minute lapse and lose a finished,
            // hashed job (upstream #410). Renew once now, best effort; resuming renews again. An
            // oversized lease is left to lapse, as it is everywhere else.
            if let (WorkError::Unreachable(_), Some(job)) = (&e, &pending) {
                keep_lease(ctx, &job.lease_id).await;
                msg = format!(
                    "error: {e}. Keeping the lease for {}; trying again in {} s.",
                    crate::util::text::printable(&job.repo_id),
                    backoff.0
                );
            }
            return Ok(Outcome::retry(pending, backoff.escalate()).say(msg, true, Some(backoff.0)));
        }
        // A local failure: the lease is already released and the checkpoint kept.
        Err(e @ (WorkError::Local(_) | WorkError::Checkpoint(_))) => {
            return Err(fatal(e.to_string()));
        }
        Err(WorkError::Stopped) => return Err(Error::Cancelled),
        Err(WorkError::Refused(e)) => {
            return Err(fatal(format!(
                "{e}. The lease lapses after 10 minutes without renewal; the request then returns to the queue."
            )));
        }
        Err(e) => {
            if opts.once {
                return Err(fatal(e.to_string()));
            }
            // The lease was given back, so the same row may be offered again at once: pause first.
            let msg = format!("error: {e}. Taking the next job in {} s.", backoff.0);
            return Ok(Outcome::retry(None, backoff.escalate()).say(msg, true, Some(backoff.0)));
        }
    };
    Ok(match (polled, opts.once) {
        (Polled::Nothing, true) => {
            Outcome::exit(0).say("No work is queued right now.".into(), false, None)
        }
        (Polled::Nothing, false) => Outcome::retry(None, backoff.reset()).say(
            format!("Nothing queued. Checking again in {} s.", opts.idle),
            false,
            Some(opts.idle),
        ),
        (Polled::NotListed, true) => Outcome::exit(1),
        // A clean run that did not list the job: the pause resets only on a listed job.
        (Polled::NotListed, false) => Outcome::retry(None, backoff.escalate()).say(
            format!("Job not listed. Taking the next job in {} s.", backoff.0),
            true,
            Some(backoff.0),
        ),
        (Polled::Listed, true) => Outcome::exit(0),
        (Polled::Listed, false) => Outcome::retry(None, backoff.reset()),
    })
}

/// The loop, with the lane already locked. Returns the exit code.
pub async fn run_locked(ctx: &Ctx, opts: &Opts, sleep: &Sleeper) -> Result<u8> {
    let mut pending = state::load(&ctx.lane).map_err(fatal)?;
    let mut backoff = Backoff::default();
    loop {
        let outcome = step(ctx, opts, pending.take(), backoff).await?;
        if let Some(m) = &outcome.message {
            match outcome.stderr {
                true => eprintln!("{m}"),
                false => println!("{m}"),
            }
        }
        if let Some(s) = outcome.sleep {
            sleep(s).await?;
        }
        if let Some(code) = outcome.exit {
            return Ok(code);
        }
        (pending, backoff) = (outcome.pending, outcome.backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_to_the_cap_and_resets() {
        let seen: Vec<u64> =
            std::iter::successors(Some(Backoff::default()), |b| Some(b.escalate()))
                .take(7)
                .map(|b| b.0)
                .collect();
        assert_eq!(seen, [30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(Backoff(300).reset(), Backoff(30));
    }
}
