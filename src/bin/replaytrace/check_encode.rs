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
    fs::{
        self,
        File,
        OpenOptions, //
    },
    io,
    path::{
        Path,
        PathBuf, //
    },
    time::Instant, //
};

use crate::{
    clip::{
        self,
        Clip, //
    },
    h264::ParameterSets,
    mp4::{
        self,
        Track, //
    },
    pattern::Pattern,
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
    Clip(clip::Error),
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
            Self::Clip(error) => error.fmt(formatter),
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

impl From<clip::Error> for Error {
    fn from(error: clip::Error) -> Self {
        Self::Clip(error)
    }
}

/// Returns the most bytes the clip of `seconds` seconds takes: over any stretch the rate
/// control spends at most the highest bitrate, plus once what its virtual buffer holds.
pub(crate) const fn clip_bytes(seconds: u32) -> u64 {
    let millis = seconds as u64 * MILLIS_PER_SECOND + stream::RATE_CONTROL_WINDOW_MS as u64;
    stream::MAX_BITRATE * millis / MILLIS_PER_SECOND / BITS_PER_BYTE
}

/// Encodes `seconds` of the test pattern and writes the clip to `out`.
pub(crate) fn run(seconds: u32, out: &Path) -> Result<(), Error> {
    // A file that cannot be written is found out now, not after the minutes an encode takes.
    let is_new = claim(out).map_err(|source| Error::File {
        path: out.to_owned(),
        source,
    })?;

    let result = encode_to(seconds, out);
    if result.is_err() && is_new {
        // The file was made for this clip and holds none of it. Whether it could be removed
        // changes nothing about the error to report.
        let _ = fs::remove_file(out);
    }
    result
}

/// Makes sure that `out` can be written, creating it if it is not there, and returns whether
/// it was created. A file that exists keeps what it holds until the clip replaces it.
fn claim(out: &Path) -> io::Result<bool> {
    let mut options = OpenOptions::new();
    options.write(true);
    match options.clone().create_new(true).open(out) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            options.open(out).map(|_| false)
        }
        Err(error) => Err(error),
    }
}

/// Encodes `seconds` of the test pattern and writes the clip to `out`, which [`claim`] found
/// writable.
fn encode_to(seconds: u32, out: &Path) -> Result<(), Error> {
    let mut encoder = Encoder::new()?;
    println!(
        "encoding on {} with {} tuning",
        encoder.gpu_name(),
        encoder.tuning_name()
    );

    let frame_count = seconds * stream::FRAMES_PER_SECOND;
    let frame_time = |frame: u32| Duration::from_secs(u64::from(frame)) / stream::FRAMES_PER_SECOND;

    let pattern = Pattern::new(stream::WIDTH as usize, stream::HEIGHT as usize);
    let mut clip = Clip::with_room_for(frame_count as usize, clip_bytes(seconds) as usize);
    let mut encode_times = Vec::with_capacity(frame_count as usize);

    // Nothing in this loop allocates. The pattern draws into the encoder's own buffer, the
    // encoder reuses the objects it made at start-up, the clip refuses a picture that does not
    // fit in its block, and `encode_times` has room for every frame.
    let started = Instant::now();
    for frame in 0..frame_count {
        pattern.draw(frame, encoder.pixels());
        let encoded = encoder.encode()?;
        clip.push(encoded.bitstream, frame_time(frame), encoded.is_idr)?;
        encode_times.push(encoded.encode_time);
    }
    let elapsed = started.elapsed();

    let parameter_sets =
        ParameterSets::find(encoder.parameter_sets()).ok_or(Error::ParameterSets)?;
    let track = Track {
        sps: parameter_sets.sps,
        pps: parameter_sets.pps,
        samples: clip.samples(),
        data: clip.bytes(),
        end: frame_time(frame_count),
    };
    File::create(out)
        .and_then(|mut file| mp4::write(&track, &mut file))
        .map_err(|source| Error::File {
            path: out.to_owned(),
            source,
        })?;

    encode_times.sort_unstable();
    let milliseconds = |percent| {
        percentile(&encode_times, percent)
            .unwrap_or_default()
            .as_secs_f64()
            * MILLIS_PER_SECOND as f64
    };
    let clip_bits = clip.bytes().len() as f64 * BITS_PER_BYTE as f64;
    println!(
        "wrote {}: {frame_count} frames, {:.1} MB, encoded at {:.0} frames per second",
        out.display(),
        clip.bytes().len() as f64 / BYTES_PER_MEGABYTE,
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
    #![expect(clippy::unwrap_used, reason = "a failed test may panic")]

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

    /// Returns a path in the system's directory for temporary files that no other test and no
    /// other run of the tests uses.
    fn scratch_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("replaytrace-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn given_no_file_when_claimed_then_it_is_created_and_reported_as_new() {
        let path = scratch_path("new.mp4");

        let is_new = claim(&path).unwrap();

        assert!(is_new);
        assert!(path.exists());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn given_a_file_when_claimed_then_it_keeps_its_content_and_is_not_new() {
        let path = scratch_path("kept.mp4");
        fs::write(&path, b"an earlier clip").unwrap();

        let is_new = claim(&path).unwrap();

        assert!(!is_new);
        assert_eq!(fs::read(&path).unwrap(), b"an earlier clip");
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn given_a_directory_that_does_not_exist_when_a_file_in_it_is_claimed_then_it_fails() {
        let path = scratch_path("missing-directory").join("clip.mp4");

        assert!(claim(&path).is_err());
    }
}
