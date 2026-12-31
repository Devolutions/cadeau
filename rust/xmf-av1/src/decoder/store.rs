//! Frames that the decoder keeps, and the memory of those that it does not need anymore.

use std::sync::{Arc, Mutex};

use super::tile::{TileParts, WorkMemory};
use crate::block::SavedMvs;
use crate::entropy::Cdfs;
use crate::filter::RowBuffer;
use crate::frame::{Format, Samples};
use crate::header::{FrameHeader, SequenceHeader};
use crate::memory::{Boxed, OutOfMemory};
use crate::picture::{Grid, Plane};
use crate::sample::Sample;

/// What the next frames can use of a frame: section 7.20 of the specification.
#[derive(Debug)]
pub struct StoredFrame {
    pub sequence: Arc<SequenceHeader>,
    pub header: Arc<FrameHeader>,
    pub samples: Arc<Samples>,
    pub format: Format,
    pub cdfs: Arc<Boxed<Cdfs>>,
    /// `None` for intra frames.
    pub motion: Option<SavedMvs>,
    /// Segment of each block of 4x4. `None` when they are all 0.
    pub segments: Option<Arc<Grid<u8>>>,
}

/// Frames that can be used again.
const MAX_POOLED: usize = 3;

/// Memory for the samples and the tiles of frames with one type of samples.
#[derive(Debug)]
pub struct SamplePool<S> {
    planes: Vec<[Plane<S>; 3]>,
    /// For the tiles of a frame.
    pub parts: Vec<TileParts<S>>,
    /// Rows between the decoding and the filters, when these have their own thread.
    pub rows: Vec<RowBuffer<S>>,
    /// One for each thread.
    pub work: Mutex<Vec<WorkMemory<S>>>,
}

impl<S> Default for SamplePool<S> {
    fn default() -> Self {
        Self {
            planes: Vec::new(),
            parts: Vec::new(),
            rows: Vec::new(),
            work: Mutex::default(),
        }
    }
}

impl<S> SamplePool<S> {
    /// Returns the memory of an old frame, or empty planes.
    pub fn take_planes(&mut self) -> [Plane<S>; 3]
    where
        S: Default,
    {
        self.planes.pop().unwrap_or_default()
    }
}

/// Memory of old frames.
#[derive(Debug, Default)]
pub struct Pool {
    eight: SamplePool<u8>,
    ten: SamplePool<u16>,
    pub motion: Vec<SavedMvs>,
}

impl Pool {
    /// Takes the memory of a frame, when nothing else uses it.
    pub fn recycle(&mut self, samples: Arc<Samples>) {
        match Arc::into_inner(samples) {
            Some(Samples::Eight(planes)) if self.eight.planes.len() < MAX_POOLED => self.eight.planes.push(planes),
            Some(Samples::Ten(planes)) if self.ten.planes.len() < MAX_POOLED => self.ten.planes.push(planes),
            _ => (),
        }
    }
}

/// Samples that a [`StoredFrame`] can have.
pub trait StoredSample: Sample {
    /// Returns the planes, if they have samples of this type.
    fn planes(samples: &Samples) -> Option<&[Plane<Self>; 3]>;

    fn wrap(planes: [Plane<Self>; 3]) -> Samples;

    /// Copies the samples of a frame, in the memory of an old one if there is one.
    fn copy(pool: &mut Pool, planes: &[Plane<Self>; 3]) -> Result<[Plane<Self>; 3], OutOfMemory> {
        let mut copy = Self::pool(pool).take_planes();
        for (copy, plane) in copy.iter_mut().zip(planes) {
            copy.copy_from(plane)?;
        }
        Ok(copy)
    }

    fn pool(pool: &mut Pool) -> &mut SamplePool<Self>;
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

    fn pool(pool: &mut Pool) -> &mut SamplePool<Self> {
        &mut pool.eight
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

    fn pool(pool: &mut Pool) -> &mut SamplePool<Self> {
        &mut pool.ten
    }
}
