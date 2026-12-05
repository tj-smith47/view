//! `install-artifact`: installs a release archive into an empty folder with
//! an environment that holds nothing else, then checks that it starts,
//! passes its own doctor and edits a file.
//!
//! ```text
//! cargo run -p view-harness --bin install-artifact -- \
//!     --artifact view-local-x86_64-unknown-linux-gnu.tar.gz --unsigned
//! ```
//!
//! The scratch folder is removed after a run that passes and kept after one
//! that fails, so what the failing check saw can be read.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use view_harness::install::{self, Options};

#[derive(Debug, Parser)]
#[command(about = "Install a release archive into an empty folder and edit a file with it")]
struct Args {
    /// The archive scripts/package-bundle.sh archive wrote.
    #[arg(long)]
    artifact: PathBuf,
    /// Skip the signature check, for a bundle staged on this machine.
    #[arg(long)]
    unsigned: bool,
    /// Accept a bundle whose editor loads libraries from outside the bundle
    /// and the system's library folders, printing them as a note, for a
    /// bundle staged on this machine from a local engine.
    #[arg(long)]
    this_machine_only: bool,
    /// The certificate identity cosign verify-blob requires, as a regular
    /// expression. Defaults to this repository's release workflow on a tag.
    #[arg(long)]
    identity: Option<String>,
    /// The folder the run's scratch folder is made in. Defaults to the
    /// system's temporary folder.
    #[arg(long)]
    work: Option<PathBuf>,
}

fn main() -> ExitCode {
    view_proc::prepare_to_tie_children();
    let args = Args::parse();
    let base = args.work.unwrap_or_else(std::env::temp_dir);
    let scratch = base.join(format!("view-install-{}", std::process::id()));
    if let Err(err) = std::fs::create_dir_all(&base).and_then(|()| std::fs::create_dir(&scratch)) {
        println!("FAIL scratch: could not make {}: {err}", scratch.display());
        return ExitCode::FAILURE;
    }
    let options = Options {
        artifact: args.artifact,
        unsigned: args.unsigned,
        identity: args.identity.unwrap_or_else(install::release_identity),
        this_machine_only: args.this_machine_only,
    };
    match install::run(&options, &scratch, &mut |line| println!("{line}")) {
        Ok(()) => {
            let removed = std::fs::remove_dir_all(&scratch);
            match removed {
                Ok(()) => println!("PASS (scratch folder removed)"),
                Err(err) => println!(
                    "PASS (the scratch folder {} could not be removed: {err})",
                    scratch.display()
                ),
            }
            ExitCode::SUCCESS
        }
        Err(failure) => {
            println!("FAIL {failure}");
            println!("the scratch folder is kept at {}", scratch.display());
            ExitCode::FAILURE
        }
    }
}
