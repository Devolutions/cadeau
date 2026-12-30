//! Frames that the decoder keeps, and the memory of those that it does not need anymore.

use std::sync::Arc;

use crate::block::SavedMvs;
use crate::entropy::Cdfs;
use crate::frame::{ChromaFormat, Samples};
use crate::header::FrameHeader;
use crate::picture::{Grid, Plane};
use crate::sample::Sample;

/// What the next frames can use of a frame: section 7.20 of the specification.
#[derive(Debug)]
pub struct StoredFrame {
    pub header: Arc<FrameHeader>,
    pub samples: Arc<Samples>,
    pub format: ChromaFormat,
    pub cdfs: Arc<Cdfs>,
    /// `None` for intra frames.
    pub motion: Option<SavedMvs>,
    /// Segment of each block of 4x4. `None` when they are all 0.
    pub segments: Option<Arc<Grid<u8>>>,
}

/// Frames that can be used again.
const MAX_POOLED: usize = 3;

/// Memory of old frames.
#[derive(Debug, Default)]
pub struct Pool {
    eight: Vec<[Plane<u8>; 3]>,
    ten: Vec<[Plane<u16>; 3]>,
}

impl Pool {
    /// Takes the memory of a frame, when nothing else uses it.
    pub fn recycle(&mut self, samples: Arc<Samples>) {
        match Arc::into_inner(samples) {
            Some(Samples::Eight(planes)) if self.eight.len() < MAX_POOLED => self.eight.push(planes),
            Some(Samples::Ten(planes)) if self.ten.len() < MAX_POOLED => self.ten.push(planes),
            _ => (),
        }
    }
}

/// Samples that a [`StoredFrame`] can have.
pub trait StoredSample: Sample {
    /// Returns the planes, if they have samples of this type.
    fn planes(samples: &Samples) -> Option<&[Plane<Self>; 3]>;

    fn wrap(planes: [Plane<Self>; 3]) -> Samples;

    /// Returns the memory of an old frame, or empty planes.
    fn take_planes(pool: &mut Pool) -> [Plane<Self>; 3];
}

impl StoredSample for u8 {
    fn planes(samples: &Samples) -> Option<&[Plane<Self>; 3]> {
        match samples {
            Samples::Eight(planes) => Some(planes),
            Samples::Ten(_) => None,
        }
    }

    fn wrap(planes: [Plane<Self>; 3]) -> Samples {
        Samples::Eight(planes)
    }

    fn take_planes(pool: &mut Pool) -> [Plane<Self>; 3] {
        pool.eight.pop().unwrap_or_default()
    }
}

impl StoredSample for u16 {
    fn planes(samples: &Samples) -> Option<&[Plane<Self>; 3]> {
        match samples {
            Samples::Ten(planes) => Some(planes),
            Samples::Eight(_) => None,
        }
    }

    fn wrap(planes: [Plane<Self>; 3]) -> Samples {
        Samples::Ten(planes)
    }

    fn take_planes(pool: &mut Pool) -> [Plane<Self>; 3] {
        pool.ten.pop().unwrap_or_default()
    }
}
