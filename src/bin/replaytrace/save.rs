// SPDX-License-Identifier: MIT

//! Saving: writing the end of what the recorder holds to a clip file.
//!
//! A save takes a [`Tail`] of the ring, which costs the encoder the time of copying an index,
//! and writes the file from it while the encoder goes on. The pictures the tail shares cannot
//! be overwritten in the meantime, see [`ring`].
//!
//! # A clip
//!
//! A clip ends with the last picture that was complete when the save was asked for. It starts
//! at the last keyframe at or before the point asked for, because a decoder can start nowhere
//! else. So it is up to one group of pictures, a second, longer than asked. If the recorder
//! does not hold as much as was asked for, the clip is all it holds.
//!
//! # Pressing again
//!
//! A save that names no length is what a key press sends. The first press saves the last 30
//! seconds. A second press within a few seconds means that this was not enough: it writes the
//! same file again with twice the reach, and a third press with all the recorder is meant to
//! hold. Each of them ends where the first one did, so the saver keeps the tail of the first
//! press for as long as another press may follow.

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
    time::{
        Instant,
        SystemTime, //
    },
};

use crate::{
    control::Saved,
    localtime::LocalTime,
    mp4::Track,
    output::{
        self,
        Pending, //
    },
    ring::Tail,
    stream, //
};

/// How far back the recorder is meant to reach: the length of the longest clip of a press.
pub(crate) const BUFFER_SECONDS: u32 = 120;
/// How far back the clip of a first press reaches. Half a minute covers most of what makes a
/// player reach for the key, and is short enough to send to someone.
const FIRST_PRESS_SECONDS: u32 = 30;
/// How far back the clips of the presses that extend it reach, in the order of the presses:
/// twice as far, then all the recorder is meant to hold.
const LATER_PRESS_SECONDS: [u32; 2] = [2 * FIRST_PRESS_SECONDS, BUFFER_SECONDS];
/// How long after the answer to a press another press still extends its clip. Long enough to
/// see the answer and press again, short enough that a press for a new moment is not taken for
/// one.
pub(crate) const EXTEND_WINDOW: Duration = Duration::from_secs(4);

/// The reaches of the presses after one that nothing extends.
const NO_LATER_SECONDS: &[u32] = &[];

/// The directory of the clips of the only source there is so far.
const SOURCE_NAME: &str = "Test pattern";

/// Why a save wrote no clip.
#[derive(Debug)]
pub(crate) enum Error {
    /// The recorder holds no picture yet.
    Nothing,
    /// The clock of the machine gives no local time to name the clip by.
    NoLocalTime,
    /// The file could not be written.
    File(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => formatter.write_str("the recorder holds no picture yet"),
            Self::NoLocalTime => formatter.write_str("the clock gives no local time"),
            Self::File(error) => write!(formatter, "the clip could not be written: {error}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::File(error)
    }
}

/// The part of a tail that makes a clip.
#[derive(Debug, PartialEq, Eq)]
struct Cut {
    /// The index of the clip's first picture in the tail.
    from: usize,
    /// When the clip's last picture stops being shown, on the clock of the timestamps.
    end: Duration,
}

/// Returns the clip of `tail` that reaches back by `seconds`, or `None` if the tail is empty.
fn cut(tail: &Tail, seconds: u32) -> Option<Cut> {
    let end = tail.samples().last()?.timestamp + stream::FRAME_TIME;
    let reach = Duration::from_secs(u64::from(seconds));
    Some(Cut {
        from: tail.start_at(end.saturating_sub(reach)),
        end,
    })
}

/// Presses that extend each other.
struct Sequence {
    /// How far back the clips of the presses that may still follow reach, in seconds, the next
    /// one first.
    later: &'static [u32],
    /// The file the presses write.
    path: PathBuf,
    /// Until when another press extends the clip.
    open_until: Instant,
}

impl Sequence {
    /// Returns what a press at `now` saves if it extends the sequence: how many seconds back
    /// its clip reaches, how far those of the presses after it do, and the file. `None` means
    /// that the press comes too late, or after the longest clip, and starts a sequence of its
    /// own.
    fn extend(self, now: Instant) -> Option<(u32, &'static [u32], PathBuf)> {
        let (&seconds, later) = self.later.split_first()?;
        (now <= self.open_until).then_some((seconds, later, self.path))
    }
}

/// Writes clips of what the recorder holds.
///
/// # Invariants
///
/// While `sequence` is `Some`, `tail` is the tail its first press took. Otherwise `tail` is
/// released, except inside [`Saver::save`].
pub(crate) struct Saver {
    /// What the clip being written is cut from.
    tail: Tail,
    /// The sequence parameter set of the stream, as one NAL unit.
    sps: Vec<u8>,
    /// The picture parameter set of the stream, as one NAL unit.
    pps: Vec<u8>,
    /// The presses another press would extend.
    sequence: Option<Sequence>,
}

impl Saver {
    /// Returns a saver that cuts its clips from `tail`, which is empty, for a stream with the
    /// parameter sets `sps` and `pps`.
    pub(crate) fn new(tail: Tail, sps: &[u8], pps: &[u8]) -> Self {
        // INVARIANT: There is no sequence, and the tail is empty.
        Self {
            tail,
            sps: sps.to_owned(),
            pps: pps.to_owned(),
            sequence: None,
        }
    }

    /// Writes a clip of the last `seconds`, or of the length the presses so far call for.
    ///
    /// `take` fills a tail with what the recorder holds at this moment. It is called unless
    /// the save extends an earlier one.
    pub(crate) fn save(
        &mut self,
        seconds: Option<u32>,
        take: impl FnOnce(&mut Tail),
    ) -> Result<Saved, Error> {
        let extended = match seconds {
            Some(_) => None,
            None => self
                .sequence
                .take()
                .and_then(|sequence| sequence.extend(Instant::now())),
        };
        let (seconds, later, path) = match (seconds, extended) {
            // The tail of the first press is still held: the clip ends where that one did.
            (_, Some(extended)) => extended,
            (seconds, None) => {
                // INVARIANT: Whatever came before is over, so its sequence and its tail go.
                self.let_go();
                let path = new_path()?;
                take(&mut self.tail);
                match seconds {
                    // A length that was asked for is the length, whatever is pressed next.
                    Some(seconds) => (seconds, NO_LATER_SECONDS, path),
                    None => (FIRST_PRESS_SECONDS, LATER_PRESS_SECONDS.as_slice(), path),
                }
            }
        };

        let saved = self.write(seconds, &path);
        if saved.is_ok() && !later.is_empty() {
            // INVARIANT: The tail is the one of the first press, kept for the next one.
            self.sequence = Some(Sequence {
                later,
                path,
                open_until: Instant::now() + EXTEND_WINDOW,
            });
        } else {
            // INVARIANT: No press extends this one, so the blocks go back to the ring.
            self.tail.release();
        }
        saved
    }

    /// Writes the clip of the tail that reaches back by `seconds` to `path`.
    fn write(&self, seconds: u32, path: &Path) -> Result<Saved, Error> {
        let cut = cut(&self.tail, seconds).ok_or(Error::Nothing)?;
        let samples = self.tail.samples().get(cut.from..).unwrap_or_default();
        let first = samples.first().ok_or(Error::Nothing)?;
        let pieces = self.tail.pieces(cut.from);

        let track = Track {
            sps: &self.sps,
            pps: &self.pps,
            samples,
            data: &pieces,
            end: cut.end,
        };
        Pending::create(path)?.finish(&track)?;

        Ok(Saved {
            asked: u64::from(seconds),
            length: cut.end.saturating_sub(first.timestamp),
            pictures: samples.len() as u64,
            path: path.display().to_string(),
        })
    }

    /// Returns until when the saver keeps a tail for a press that may follow.
    ///
    /// Whoever drives the saver has to call [`Saver::let_go`] then: a tail that is kept keeps
    /// the ring from using its blocks again.
    pub(crate) fn holds_until(&self) -> Option<Instant> {
        self.sequence.as_ref().map(|sequence| sequence.open_until)
    }

    /// Ends the sequence of presses and lets go of its tail.
    pub(crate) fn let_go(&mut self) {
        // INVARIANT: No sequence, and the tail released.
        self.sequence = None;
        self.tail.release();
    }
}

/// Returns the file for a clip that is saved now.
fn new_path() -> Result<PathBuf, Error> {
    let now = LocalTime::at(SystemTime::now()).ok_or(Error::NoLocalTime)?;
    Ok(output::clip_path(SOURCE_NAME, now)?)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a failed test may panic")]

    use super::*;
    use crate::ring::{
        Ring,
        Size, //
    };

    /// Returns a ring that holds 122 seconds of small pictures, as the recorder's does.
    fn ring() -> Ring {
        Ring::new(Size {
            pictures: (BUFFER_SECONDS + 2) as usize * stream::FRAMES_PER_SECOND as usize,
            block_bytes: 4096,
            ring_blocks: 32,
            spare_blocks: 8,
        })
    }

    /// Returns when picture `number` of a stream at the nominal rate is shown.
    fn shown_at(number: u64) -> Duration {
        Duration::from_secs(number) / stream::FRAMES_PER_SECOND
    }

    /// Adds picture `number` of that stream to `ring`. Each second starts with a keyframe.
    fn push(ring: &mut Ring, number: u64) {
        let is_sync = number.is_multiple_of(u64::from(stream::IDR_PERIOD));
        let [.., high, low] = number.to_be_bytes();
        let access_unit = [0, 0, 1, 0x65, high, low, 0xFF];
        ring.push(&access_unit, shown_at(number), is_sync).unwrap();
    }

    /// Returns the numbers of the first and the last picture of the clip `cut` of `tail`,
    /// read back from their bytes.
    fn first_and_last(tail: &Tail, cut: &Cut) -> (u64, u64) {
        let bytes = tail.pieces(cut.from).concat();
        let (pictures, _) = bytes.as_chunks::<8>();
        let number = |picture: &[u8; 8]| u64::from(u16::from_be_bytes([picture[5], picture[6]]));
        (
            number(pictures.first().unwrap()),
            number(pictures.last().unwrap()),
        )
    }

    #[test]
    fn given_three_presses_when_each_clip_is_cut_then_they_reach_30_60_and_120_s_to_one_end() {
        let mut ring = ring();
        // 125 seconds and half a group, so that the presses come in the middle of a group.
        let pressed_after = 125 * 60 + 30;
        for number in 0..pressed_after {
            push(&mut ring, number);
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);
        // The recorder goes on between the presses, for longer than they may take.
        for number in pressed_after..pressed_after + 20 * 60 {
            push(&mut ring, number);
        }

        let [twice, whole] = LATER_PRESS_SECONDS;
        let cuts = [FIRST_PRESS_SECONDS, twice, whole].map(|seconds| cut(&tail, seconds).unwrap());

        let last = pressed_after - 1;
        let [short, medium, long] = &cuts;
        // The point asked for lies half a group behind a keyframe each time.
        assert_eq!(
            first_and_last(&tail, short),
            (last + 1 - 30 * 60 - 30, last)
        );
        assert_eq!(
            first_and_last(&tail, medium),
            (last + 1 - 60 * 60 - 30, last)
        );
        assert_eq!(
            first_and_last(&tail, long),
            (last + 1 - 120 * 60 - 30, last)
        );
        for cut in &cuts {
            assert_eq!(cut.end, shown_at(pressed_after - 1) + stream::FRAME_TIME);
        }
    }

    #[test]
    fn given_less_than_was_asked_for_when_a_clip_is_cut_then_it_is_all_there_is() {
        let mut ring = ring();
        for number in 0..10 * 60 {
            push(&mut ring, number);
        }
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        let cut = cut(&tail, FIRST_PRESS_SECONDS).unwrap();

        assert_eq!(cut.from, 0);
        assert_eq!(first_and_last(&tail, &cut), (0, 10 * 60 - 1));
    }

    #[test]
    fn given_no_picture_when_a_clip_is_cut_then_there_is_none() {
        let mut ring = ring();
        let mut tail = ring.empty_tail();
        ring.tail(&mut tail);

        assert_eq!(cut(&tail, FIRST_PRESS_SECONDS), None);
    }

    /// Returns the sequence after a first press that was answered at `answered`.
    fn after_first_press(answered: Instant) -> Sequence {
        Sequence {
            later: &LATER_PRESS_SECONDS,
            path: PathBuf::from("clip.mp4"),
            open_until: answered + EXTEND_WINDOW,
        }
    }

    #[test]
    fn given_presses_inside_the_window_when_each_extends_the_last_then_they_take_60_and_120_s() {
        let answered = Instant::now();

        let (second, later, path) = after_first_press(answered)
            .extend(answered + EXTEND_WINDOW)
            .unwrap();
        let third = Sequence {
            later,
            path,
            open_until: answered + EXTEND_WINDOW,
        }
        .extend(answered);

        assert_eq!(second, 60);
        let (third, later, path) = third.unwrap();
        assert_eq!(third, 120);
        assert!(later.is_empty());
        assert_eq!(path, Path::new("clip.mp4"));
    }

    #[test]
    fn given_a_press_after_the_window_when_it_is_looked_at_then_it_extends_nothing() {
        let answered = Instant::now();
        let too_late = answered + EXTEND_WINDOW + Duration::from_millis(1);

        assert!(after_first_press(answered).extend(too_late).is_none());
    }

    #[test]
    fn given_a_press_after_the_longest_clip_when_it_is_looked_at_then_it_extends_nothing() {
        let answered = Instant::now();
        let after_third_press = Sequence {
            later: &[],
            path: PathBuf::new(),
            open_until: answered + EXTEND_WINDOW,
        };

        assert!(after_third_press.extend(answered).is_none());
    }
}
