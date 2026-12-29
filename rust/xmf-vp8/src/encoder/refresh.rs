//! Background refresh: a few macroblocks of each frame get a better quality, in turn.

use crate::common::memory::{copied, filled};
use crate::common::modes::{MbMode, ModeInfo, RefFrame};
use crate::encoder::config::ScreenContent;

/// The segment of the macroblocks that get a better quality.
pub(crate) const REFRESHED: u8 = 1;

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct BackgroundRefresh {
    /// Whether each macroblock can be refreshed: it can if this is zero. Negative values are the number of rounds to
    /// wait. Macroblocks that move are positive, and have to become static first.
    states: Vec<i8>,
    /// Whether to refresh each macroblock in the current frame.
    is_refreshed: Vec<bool>,
    /// The macroblock at which the next frame starts.
    next: usize,
}

/// What the number of macroblocks to refresh depends on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RefreshInput {
    pub(crate) is_key_frame: bool,
    pub(crate) q_index: i32,
    pub(crate) frames_since_key: i32,
    /// Number of macroblocks without coefficients in the last frame.
    pub(crate) skipped_mbs: usize,
    pub(crate) screen_content: ScreenContent,
}

impl BackgroundRefresh {
    /// Returns `None` if there is not enough memory.
    pub(crate) fn new(macroblocks: usize) -> Option<Self> {
        Some(Self {
            states: filled(0, macroblocks)?,
            is_refreshed: filled(false, macroblocks)?,
            next: 0,
        })
    }

    /// Returns a copy, or `None` if there is not enough memory.
    pub(crate) fn try_clone(&self) -> Option<Self> {
        Some(Self {
            states: copied(&self.states)?,
            is_refreshed: copied(&self.is_refreshed)?,
            next: self.next,
        })
    }

    /// Goes back to a copy, without any allocation.
    pub(crate) fn restore(&mut self, copy: &Self) {
        self.states.copy_from_slice(&copy.states);
        self.is_refreshed.copy_from_slice(&copy.is_refreshed);
        self.next = copy.next;
    }

    /// Chooses the macroblocks to refresh in a frame.
    pub(crate) fn start_frame(&mut self, input: RefreshInput) {
        self.is_refreshed.fill(false);
        let macroblocks = self.states.len();
        let mut count = max_refreshed_mbs(macroblocks, input);
        if input.is_key_frame || count == 0 {
            return;
        }
        let start = self.next;
        loop {
            let state = &mut self.states[self.next];
            match *state {
                0 => {
                    self.is_refreshed[self.next] = true;
                    count -= 1;
                }
                1.. => {}
                _ => *state += 1,
            }
            self.next = (self.next + 1) % macroblocks;
            if count == 0 || self.next == start {
                break;
            }
        }
    }

    pub(crate) fn segment(&self, mb: usize) -> u8 {
        if self.is_refreshed[mb] {
            REFRESHED
        } else {
            0
        }
    }

    /// Updates a macroblock of an inter frame, once it is encoded.
    pub(crate) fn update(&mut self, mb: usize, info: &ModeInfo) {
        let state = &mut self.states[mb];
        if info.segment_id == REFRESHED {
            *state = -1;
        } else if info.mode == MbMode::ZeroMv && info.ref_frame == RefFrame::Last {
            if *state == 1 {
                *state = 0;
            }
        } else {
            *state = 1;
        }
    }
}

fn max_refreshed_mbs(macroblocks: usize, input: RefreshInput) -> usize {
    let high_q = match input.screen_content {
        ScreenContent::Off => return macroblocks / 20,
        ScreenContent::On => 100,
        ScreenContent::LimitOvershoot => 80,
    };
    if input.q_index >= high_q {
        macroblocks / 10
    } else if input.frames_since_key > 250
        && input.q_index < 20
        && input.skipped_mbs > (0.95 * macroblocks as f64) as usize
    {
        // The whole frame is static, and already has a good quality.
        0
    } else {
        macroblocks / 20
    }
}
