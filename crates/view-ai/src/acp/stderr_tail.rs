//! The last lines an agent wrote to its stderr, kept for the message that
//! reports its crash.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

/// How many of the agent's last stderr lines a crash message quotes.
pub(crate) const TAIL_LINES: usize = 8;
/// How much of one stderr line is kept.
pub(crate) const LINE_CHARS: usize = 200;
/// The longest run read as one line, so a stream with no newline is still
/// read in bounded pieces.
const READ_CHUNK: u64 = 64 * 1024;

/// The agent's last stderr lines, cleaned for display and bounded in count
/// and length.
#[derive(Clone, Default)]
struct StderrTail(Arc<Mutex<VecDeque<String>>>);

impl StderrTail {
    fn push(&self, line: &str) {
        let cleaned = view_core::printable::clean(line.trim());
        if cleaned.is_empty() {
            return;
        }
        let line: String = cleaned.chars().take(LINE_CHARS).collect();
        let mut lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if lines.len() == TAIL_LINES {
            lines.pop_front();
        }
        lines.push_back(line);
    }

    /// The kept lines joined into one, or `None` when the agent wrote none.
    fn summary(&self) -> Option<String> {
        let lines = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (!lines.is_empty()).then(|| lines.iter().cloned().collect::<Vec<_>>().join("; "))
    }
}

/// How long a crash report waits for the rest of the agent's stderr.
const DRAIN: std::time::Duration = std::time::Duration::from_millis(200);

/// The agent's stderr as it is read in the background, and the lines it
/// has left so far.
pub(crate) struct StderrWatch {
    tail: StderrTail,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl StderrWatch {
    /// Starts reading `stream` on `runtime`; with no stream, keeps nothing.
    pub(crate) fn start<R>(runtime: &tokio::runtime::Runtime, stream: Option<R>) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let tail = StderrTail::default();
        let task = stream.map(|stream| runtime.spawn(collect(stream, tail.clone())));
        Self { tail, task }
    }

    /// The agent's last stderr lines joined into one, once the stream has
    /// ended or [`DRAIN`] has passed. The agent is gone by now, so its
    /// stderr ends unless a process it started still holds the pipe, and
    /// the bound keeps such a holder from delaying the report.
    pub(crate) async fn last_lines(self) -> Option<String> {
        if let Some(task) = self.task {
            let _ = tokio::time::timeout(DRAIN, task).await;
        }
        self.tail.summary()
    }
}

/// Reads `stream` to its end, keeping its last lines in `tail`. Reading is
/// also what keeps an agent that logs a lot from stalling on a full pipe.
async fn collect<R: AsyncRead + Unpin>(stream: R, tail: StderrTail) {
    let mut reader = BufReader::new(stream);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match (&mut reader)
            .take(READ_CHUNK)
            .read_until(b'\n', &mut raw)
            .await
        {
            Ok(0) | Err(_) => return,
            Ok(_) => tail.push(&String::from_utf8_lossy(&raw)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_keeps_the_last_lines_cleaned_and_cut_short() {
        let tail = StderrTail::default();
        assert_eq!(tail.summary(), None);
        for n in 0..20 {
            tail.push(&format!("line {n}\n"));
        }
        tail.push(&format!("\x1b]0;x\x07{}", "y".repeat(500)));
        let summary = tail.summary().unwrap_or_default();
        assert!(summary.starts_with("line 13; "), "{summary}");
        assert!(!summary.contains('\x1b') && !summary.contains('\x07'));
        let last = summary.rsplit("; ").next().unwrap_or_default();
        assert!(last.chars().count() <= LINE_CHARS, "{last}");
    }
}
