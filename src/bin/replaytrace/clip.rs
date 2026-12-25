// SPDX-License-Identifier: MIT

//! The encoded video, held in memory until it is written to a file.
//!
//! The recorder never touches the disk while a game runs, so everything the encoder produces
//! waits in a block of memory that is set aside up front and never grows.

#![forbid(unsafe_code)]

use core::{
    fmt,
    time::Duration, //
};

use crate::{
    h264,
    mp4::Sample, //
};

/// The error of adding to a clip that has no room left.
#[derive(Debug)]
pub(crate) struct Full;

impl fmt::Display for Full {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the encoded video outgrew the memory set aside for it")
    }
}

/// Encoded pictures in the order they were encoded, in the form an MP4 file stores them.
///
/// # Invariants
///
/// - The sizes of `samples` add up to `used`, which is at most `bytes.len()`.
/// - `bytes` keeps its length and `samples` its capacity, so neither ever reallocates.
pub(crate) struct Clip {
    /// The block of memory. Its first `used` bytes are the samples, one after the other.
    bytes: Vec<u8>,
    /// How much of `bytes` holds samples.
    used: usize,
    /// What each sample is and where it ends.
    samples: Vec<Sample>,
}

impl Clip {
    /// Sets aside memory for `samples` pictures that take `bytes` bytes together.
    pub(crate) fn with_room_for(samples: usize, bytes: usize) -> Self {
        // INVARIANT: No sample is stored and none of the block is used.
        Self {
            bytes: vec![0; bytes],
            used: 0,
            samples: Vec::with_capacity(samples),
        }
    }

    /// Adds one picture, which the encoder wrote as the annex B byte stream `access_unit`.
    ///
    /// Never allocates: a picture there is no room for is refused and the clip stays as it was.
    pub(crate) fn push(
        &mut self,
        access_unit: &[u8],
        timestamp: Duration,
        is_sync: bool,
    ) -> Result<(), Full> {
        if self.samples.len() == self.samples.capacity() {
            return Err(Full);
        }
        let free = self.bytes.get_mut(self.used..).ok_or(Full)?;
        let written = h264::write_length_prefixed(access_unit, free).ok_or(Full)?;
        let size = u32::try_from(written).map_err(|_| Full)?;

        // INVARIANT: The sample's bytes were written right after the ones in use, within the
        // block, and the capacity check above keeps this `push` from reallocating.
        self.used += written;
        self.samples.push(Sample {
            timestamp,
            size,
            is_sync,
        });
        Ok(())
    }

    /// Returns what is known about each picture, in encoding order.
    pub(crate) fn samples(&self) -> &[Sample] {
        &self.samples
    }

    /// Returns the pictures back to back, each a run of NAL units behind their lengths.
    pub(crate) fn bytes(&self) -> &[u8] {
        // By the type invariant `used` is within `bytes`.
        self.bytes.get(..self.used).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An access unit of one NAL unit with three bytes.
    const ACCESS_UNIT: [u8; 7] = [0, 0, 0, 1, 0x65, 0x11, 0x22];
    /// What `ACCESS_UNIT` takes in a clip: the NAL unit and its length.
    const STORED_SIZE: usize = h264::LENGTH_SIZE + 3;

    #[test]
    fn given_room_when_a_picture_is_added_then_it_is_stored_behind_its_length() {
        let mut clip = Clip::with_room_for(1, STORED_SIZE);

        let result = clip.push(&ACCESS_UNIT, Duration::from_millis(5), true);

        assert!(result.is_ok());
        assert_eq!(clip.bytes(), [0, 0, 0, 3, 0x65, 0x11, 0x22]);
        assert_eq!(clip.samples().len(), 1);
        let sample = &clip.samples()[0];
        assert_eq!(sample.size as usize, STORED_SIZE);
        assert_eq!(sample.timestamp, Duration::from_millis(5));
        assert!(sample.is_sync);
    }

    #[test]
    fn given_no_room_for_the_bytes_when_a_picture_is_added_then_the_clip_stays_as_it_was() {
        let mut clip = Clip::with_room_for(2, STORED_SIZE + 1);
        assert!(clip.push(&ACCESS_UNIT, Duration::ZERO, true).is_ok());

        let result = clip.push(&ACCESS_UNIT, Duration::from_millis(5), false);

        assert!(result.is_err());
        assert_eq!(clip.samples().len(), 1);
        assert_eq!(clip.bytes().len(), STORED_SIZE);
    }

    #[test]
    fn given_as_many_pictures_as_planned_when_one_more_is_added_then_it_is_refused() {
        let mut clip = Clip::with_room_for(1, 2 * STORED_SIZE);
        assert!(clip.push(&ACCESS_UNIT, Duration::ZERO, true).is_ok());

        let result = clip.push(&ACCESS_UNIT, Duration::from_millis(5), false);

        assert!(result.is_err());
        assert_eq!(clip.samples().len(), 1);
    }
}
