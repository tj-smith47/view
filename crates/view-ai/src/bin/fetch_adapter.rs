//! `view-fetch-adapter`: downloads a pinned agent adapter's tarball, checks
//! it against the pin this build carries, and writes it into a folder under
//! the name a release ships it by. The release workflow runs it once and
//! hands the file to every packaging job.
//!
//! ```text
//! cargo run --release -p view-ai --bin view-fetch-adapter -- claude-code adapter
//! ```

use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    view_proc::prepare_to_tie_children();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [id, folder] = args.as_slice() else {
        eprintln!("usage: view-fetch-adapter <adapter id> <folder>");
        return ExitCode::from(2);
    };
    match view_ai::fetch_pinned_tarball(id, Path::new(folder)) {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("view-fetch-adapter: {err}");
            ExitCode::FAILURE
        }
    }
}
