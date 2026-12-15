//! Times a hybrid torrent build of a folder (what `pf seed` and `pf submit` hash), for comparing with
//! the Python client's `pirateface.seed.hybrid.build` on the same files. Prints seconds, both
//! infohashes (they must match Python's) and the threads used. Reads only.
//!
//!     cargo run --release --example hash_folder -- <folder> [threads] [sums]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use pirateface::torrent::hybrid::{self, Options};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let Some(root) = args.next().map(PathBuf::from) else {
        eprintln!("usage: hash_folder <folder> [threads] [sums]");
        return ExitCode::from(2);
    };
    let threads = args.next().and_then(|t| t.parse().ok()).unwrap_or(1);
    let keep_sums = args.next().is_some_and(|s| s == "sums");
    let trackers = vec!["udp://tracker.invalid:1".to_owned()];
    let t0 = Instant::now();
    let opts = Options {
        threads,
        keep_sums,
        ..Options::default()
    };
    match hybrid::build(&root, None, &trackers, None, opts) {
        Ok(b) => {
            println!(
                "{:.3}\t{}\t{}\t{threads}",
                t0.elapsed().as_secs_f64(),
                b.v1,
                b.v2
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
