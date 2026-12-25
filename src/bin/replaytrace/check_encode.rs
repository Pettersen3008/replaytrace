// SPDX-License-Identifier: MIT

//! `replaytrace check-encode`: encode the test pattern on the GPU and write it as an MP4 file.
//!
//! The command works the way the recorder will. Pictures are encoded one by one into a block
//! of memory that was set aside before the first one, and the file is written from that block
//! after the last one. The pictures come from [`Pattern`], where the recorder will get them
//! from a game.

#![forbid(unsafe_code)]

use core::{
    fmt,
    time::Duration, //
};
use std::{
    io,
    path::{
        Path,
        PathBuf, //
    },
    time::Instant, //
};

use crate::{
    h264::ParameterSets,
    mp4::Track,
    output::Pending,
    pattern::Pattern,
    ring::{
        self,
        Ring,
        Size, //
    },
    stream,
    vulkan::{
        self,
        Encoder, //
    },
};

/// Bits in a byte, for turning a bitrate into a size.
const BITS_PER_BYTE: u64 = 8;
/// Milliseconds in a second.
const MILLIS_PER_SECOND: u64 = 1000;
/// Bits per second in a megabit per second.
const BITS_PER_MEGABIT: f64 = 1_000_000.0;
/// Bytes in a megabyte.
const BYTES_PER_MEGABYTE: f64 = 1_000_000.0;

/// The percentile that is the median.
const MEDIAN: usize = 50;
/// The percentile reported as the slow end of the encode times. A game stutters on its slowest
/// frames, not on its typical one.
const SLOW_END: usize = 99;
/// The whole, in percent.
const PERCENT: usize = 100;

/// Why the command failed.
#[derive(Debug)]
pub(crate) enum Error {
    /// The GPU cannot encode, or failed while encoding.
    Encoder(vulkan::Error),
    /// The driver's parameter sets are not a sequence and a picture parameter set.
    ParameterSets,
    /// A picture the encoder produced could not be kept.
    Picture(ring::Error),
    /// The encoder produced more than the memory set aside for the clip holds.
    Outgrown,
    /// The file could not be written.
    File {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encoder(error) => error.fmt(formatter),
            Self::ParameterSets => {
                formatter.write_str("the driver returned no H.264 parameter sets for the stream")
            }
            Self::Picture(error) => error.fmt(formatter),
            Self::Outgrown => {
                formatter.write_str("the encoded video outgrew the memory set aside for it")
            }
            Self::File { path, source } => {
                write!(formatter, "cannot write {}: {source}", path.display())
            }
        }
    }
}

impl From<vulkan::Error> for Error {
    fn from(error: vulkan::Error) -> Self {
        Self::Encoder(error)
    }
}

impl From<ring::Error> for Error {
    fn from(error: ring::Error) -> Self {
        Self::Picture(error)
    }
}

/// Encodes `seconds` of the test pattern and writes the clip to `out`.
pub(crate) fn run(seconds: u32, out: &Path) -> Result<(), Error> {
    let in_file = |source| Error::File {
        path: out.to_owned(),
        source,
    };
    // Started first: a file that cannot be written is found out now, not after the minutes an
    // encode takes.
    let pending = Pending::create(out).map_err(in_file)?;

    let mut encoder = Encoder::new()?;
    println!(
        "encoding on {} with {} tuning",
        encoder.gpu_name(),
        encoder.tuning_name()
    );

    let frame_count = seconds * stream::FRAMES_PER_SECOND;
    let frame_time = |frame: u32| Duration::from_secs(u64::from(frame)) / stream::FRAMES_PER_SECOND;

    let pattern = Pattern::new(stream::WIDTH as usize, stream::HEIGHT as usize);
    // The pictures wait in a ring, as they do in the recorder. This one has room for all of
    // them, so that none is evicted.
    let mut ring = Ring::new(Size {
        pictures: frame_count as usize,
        block_bytes: ring::BLOCK_BYTES,
        ring_blocks: ring::blocks_for(stream::max_bytes(seconds), ring::BLOCK_BYTES),
        spare_blocks: 0,
    });
    let mut encode_times = Vec::with_capacity(frame_count as usize);

    // Nothing in this loop allocates. The pattern draws into the encoder's own buffer, the
    // encoder reuses the objects it made at start-up, the ring writes into the memory it
    // reserved, and `encode_times` has room for every frame.
    let started = Instant::now();
    for frame in 0..frame_count {
        pattern.draw(frame, encoder.pixels());
        let encoded = encoder.encode()?;
        ring.push(encoded.bitstream, frame_time(frame), encoded.is_idr)?;
        encode_times.push(encoded.encode_time);
    }
    let elapsed = started.elapsed();

    let mut tail = ring.empty_tail();
    ring.tail(&mut tail);
    if tail.samples().len() != frame_count as usize {
        return Err(Error::Outgrown);
    }
    let pieces = tail.pieces(0);
    let clip_bytes: usize = pieces.iter().map(|piece| piece.len()).sum();

    let parameter_sets =
        ParameterSets::find(encoder.parameter_sets()).ok_or(Error::ParameterSets)?;
    let track = Track {
        sps: parameter_sets.sps,
        pps: parameter_sets.pps,
        samples: tail.samples(),
        data: &pieces,
        end: frame_time(frame_count),
    };
    pending.finish(&track).map_err(in_file)?;

    encode_times.sort_unstable();
    let milliseconds = |percent| {
        percentile(&encode_times, percent)
            .unwrap_or_default()
            .as_secs_f64()
            * MILLIS_PER_SECOND as f64
    };
    let clip_bits = clip_bytes as f64 * BITS_PER_BYTE as f64;
    println!(
        "wrote {}: {frame_count} frames, {:.1} MB, encoded at {:.0} frames per second",
        out.display(),
        clip_bytes as f64 / BYTES_PER_MEGABYTE,
        f64::from(frame_count) / elapsed.as_secs_f64(),
    );
    println!(
        "encode time per frame: median {:.2} ms, 99th percentile {:.2} ms; \
         average bitrate {:.2} Mbit/s",
        milliseconds(MEDIAN),
        milliseconds(SLOW_END),
        clip_bits / f64::from(seconds) / BITS_PER_MEGABIT,
    );
    Ok(())
}

/// Returns the value that `percent` percent of `sorted` do not exceed, by the nearest-rank
/// method, or `None` if there are no values.
fn percentile(sorted: &[Duration], percent: usize) -> Option<Duration> {
    let rank = (sorted.len() * percent).div_ceil(PERCENT);
    sorted.get(rank.checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_hundred_times_when_the_slow_end_is_taken_then_it_is_the_99th_smallest() {
        let times: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();

        assert_eq!(
            percentile(&times, SLOW_END),
            Some(Duration::from_millis(99))
        );
        assert_eq!(percentile(&times, MEDIAN), Some(Duration::from_millis(50)));
    }

    #[test]
    fn given_a_single_time_when_any_percentile_is_taken_then_it_is_that_time() {
        let times = [Duration::from_millis(3)];

        assert_eq!(percentile(&times, MEDIAN), Some(Duration::from_millis(3)));
        assert_eq!(percentile(&times, SLOW_END), Some(Duration::from_millis(3)));
    }

    #[test]
    fn given_no_times_when_a_percentile_is_taken_then_there_is_none() {
        assert_eq!(percentile(&[], MEDIAN), None);
    }
}
