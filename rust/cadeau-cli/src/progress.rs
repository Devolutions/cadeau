//! Tells how far a long command is.

use core::ops::ControlFlow;
use std::io::{self, IsTerminal, Write};

use xmf_media::Progress;

/// Percentage on the last line of the terminal, which is removed at the end. Without a terminal, there is nothing.
#[derive(Debug)]
pub(crate) struct Meter {
    is_shown: bool,
    percent: Option<u64>,
}

impl Meter {
    pub(crate) fn new() -> Self {
        Self {
            is_shown: io::stderr().is_terminal(),
            percent: None,
        }
    }

    /// Shows the progress. This never stops the work.
    pub(crate) fn show(&mut self, progress: Progress) -> ControlFlow<()> {
        let percent = percent(progress.done, progress.total);
        if self.is_shown && self.percent != Some(percent) {
            self.percent = Some(percent);
            // The command does not need it.
            let _ = write!(io::stderr(), "\r{percent:3} %");
        }
        ControlFlow::Continue(())
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        if self.percent.is_some() {
            let _ = write!(io::stderr(), "\r     \r");
        }
    }
}

fn percent(done: u64, total: u64) -> u64 {
    let percent = u128::from(done) * 100 / u128::from(total.max(1));
    u64::try_from(percent).map_or(100, |percent| percent.min(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentages() {
        for (done, total, expected) in [
            (0, 0, 0),
            (0, 10, 0),
            (999, 1000, 99),
            (10, 10, 100),
            (11, 10, 100),
            (u64::MAX, u64::MAX, 100),
            (u64::MAX, 0, 100),
        ] {
            assert_eq!(percent(done, total), expected, "{done} of {total}");
        }
    }
}
