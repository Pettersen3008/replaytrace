// SPDX-License-Identifier: MIT

//! `replaytrace recorder`: encode without end, keep the newest two minutes, save on request.
//!
//! The recorder is two threads. The one it starts on encodes a picture sixty times a second
//! and puts it into the [`ring`]. The other listens on the control socket and carries out what
//! is asked there, one request at a time. They share the ring behind a lock that each holds
//! only to look at it or to add to it, never while a file is written, so a save does not make
//! the encoder wait.
//!
//! Games arrive with a later milestone. Until then the only pictures to record are those of
//! the test pattern, and the command has to be told to record them.

#![forbid(unsafe_code)]

use core::{
    fmt,
    time::Duration, //
};
use std::{
    fs,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError, //
    },
    thread,
    time::Instant, //
};

use crate::{
    control::{
        self,
        Listener,
        Reply,
        Request,
        Status, //
    },
    h264::ParameterSets,
    mp4,
    pattern::Pattern,
    ring::{
        self,
        Ring,
        Size, //
    },
    save::{
        self,
        Saver, //
    },
    stream,
    vulkan::{
        self,
        Encoder, //
    },
};

/// Nanoseconds in a second.
const NANOS_PER_SECOND: u64 = 1_000_000_000;

/// Seconds the ring holds beyond [`save::BUFFER_SECONDS`]: two groups of pictures. A clip
/// starts at a keyframe, up to one group before the point asked for, and when the ring is full
/// a whole group leaves it at once.
const GROUP_SLACK_SECONDS: u32 = 2 * stream::IDR_PERIOD / stream::FRAMES_PER_SECOND;
/// Seconds of pictures the pool has blocks for beyond those of the ring.
///
/// While a save keeps a tail, the blocks it shares cannot be written again, and the ring goes
/// on in these. The longest a tail is kept is a sequence of three presses: twice the window in
/// which a press extends the one before, and the time of writing three clips, for which this
/// allows four seconds. A save that takes longer still makes the recorder skip pictures.
const SAVE_SPARE_SECONDS: u32 = 2 * save::EXTEND_WINDOW.as_secs() as u32 + 4;

/// What the recorder's ring holds.
const RING_SIZE: Size = {
    let seconds = save::BUFFER_SECONDS + GROUP_SLACK_SECONDS;
    Size {
        pictures: (seconds * stream::FRAMES_PER_SECOND) as usize,
        block_bytes: ring::BLOCK_BYTES,
        ring_blocks: ring::blocks_for(stream::max_bytes(seconds), ring::BLOCK_BYTES),
        // The ends of blocks that stay empty are allowed for with the ring's blocks, which
        // `blocks_for` counts: the ring is in the spare ones only for a short while.
        spare_blocks: stream::max_bytes(SAVE_SPARE_SECONDS).div_ceil(ring::BLOCK_BYTES as u64)
            as usize,
    }
};
// A save writes at most what the pool holds, which has to fit the 32-bit sizes of the file.
const _: () = assert!(
    (RING_SIZE.ring_blocks + RING_SIZE.spare_blocks) as u64 * ring::BLOCK_BYTES as u64
        <= mp4::MAX_SAMPLE_BYTES,
    "the ring holds more than an MP4 file as `mp4` writes it"
);

/// How long the thread of the socket waits before it listens again after the socket failed, so
/// that a socket that keeps failing does not keep a processor busy.
const SOCKET_RETRY: Duration = Duration::from_secs(1);

/// Why the recorder stopped, or did not start.
#[derive(Debug)]
pub(crate) enum Error {
    /// The command was not told what to record.
    NoSource,
    /// The control socket could not be set up.
    Control(control::Error),
    /// The GPU cannot encode, or failed while encoding.
    Encoder(vulkan::Error),
    /// The driver's parameter sets are not a sequence and a picture parameter set.
    ParameterSets,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSource => formatter
                .write_str("games cannot be recorded yet: start the recorder with --test-pattern"),
            Self::Control(error) => error.fmt(formatter),
            Self::Encoder(error) => error.fmt(formatter),
            Self::ParameterSets => {
                formatter.write_str("the driver returned no H.264 parameter sets for the stream")
            }
        }
    }
}

impl From<control::Error> for Error {
    fn from(error: control::Error) -> Self {
        Self::Control(error)
    }
}

impl From<vulkan::Error> for Error {
    fn from(error: vulkan::Error) -> Self {
        Self::Encoder(error)
    }
}

/// What the two threads share.
struct Shared {
    /// The pictures.
    ring: Ring,
    /// Pictures encoded since the recorder started.
    encoded: u64,
    /// Pictures that were not stored because there was no room for them.
    skipped: u64,
    /// Pictures that were not encoded because the one before took longer than its turn.
    missed: u64,
    /// The longest a picture started after it was due.
    lateness: Duration,
}

/// Locks what the threads share.
///
/// A thread that panics while it holds the lock leaves it poisoned. Neither thread panics on
/// purpose, and the other one going on with what is there beats both stopping.
fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Returns when picture `tick` is due, counted from the first one.
///
/// Whole seconds and the rest are taken apart, so that the time is exact at every full second
/// and the pictures of an hour take an hour.
fn due(tick: u64) -> Duration {
    let rate = u64::from(stream::FRAMES_PER_SECOND);
    let nanos = tick % rate * NANOS_PER_SECOND / rate;
    // The nanoseconds are below a second, which fits a `u32`.
    Duration::new(tick / rate, nanos as u32)
}

/// Returns the picture to make after picture `tick`, when the time since the first one is
/// `elapsed`: the next one, or the latest one that is already due.
///
/// If that is not the next one, the pictures in between are missed. Making them late would
/// make every picture after them late as well.
fn following(tick: u64, elapsed: Duration) -> u64 {
    let rate = u64::from(stream::FRAMES_PER_SECOND);
    let latest_due =
        elapsed.as_secs() * rate + u64::from(elapsed.subsec_nanos()) * rate / NANOS_PER_SECOND;
    latest_due.max(tick + 1)
}

/// Records until the encoder fails. `test_pattern` says whether to record the test pattern,
/// which is the only source there is.
pub(crate) fn run(test_pattern: bool) -> Result<(), Error> {
    if !test_pattern {
        return Err(Error::NoSource);
    }

    // First, because it is what tells in an instant that a recorder already runs.
    let listener = Listener::bind()?;
    let socket = listener.path().clone();
    let result = record(listener);
    // Nobody listens any more. Whether the file could be removed changes nothing: a recorder
    // that starts later replaces a socket that does not answer.
    let _ = fs::remove_file(socket);
    result
}

/// Sets up the encoder and the ring, starts the thread of the socket and encodes.
fn record(listener: Listener) -> Result<(), Error> {
    let mut encoder = Encoder::new()?;
    let parameter_sets =
        ParameterSets::find(encoder.parameter_sets()).ok_or(Error::ParameterSets)?;

    let ring = Ring::new(RING_SIZE);
    let saver = Saver::new(ring.empty_tail(), parameter_sets.sps, parameter_sets.pps);
    let shared = Arc::new(Mutex::new(Shared {
        ring,
        encoded: 0,
        skipped: 0,
        missed: 0,
        lateness: Duration::ZERO,
    }));
    println!(
        "recording the test pattern on {} with {} tuning; listening on {}",
        encoder.gpu_name(),
        encoder.tuning_name(),
        listener.path().display()
    );
    {
        let shared = Arc::clone(&shared);
        thread::spawn(move || serve(&listener, saver, &shared));
    }

    let pattern = Pattern::new(stream::WIDTH as usize, stream::HEIGHT as usize);
    let start = Instant::now();
    let mut tick = 0;
    // Whether the last picture offered to the ring was refused. The ones after it are then not
    // even encoded until the ring has a block to write.
    let mut is_refused = false;
    let mut refused_pictures: u64 = 0;

    // Nothing in this loop allocates while pictures are stored: the pattern draws into the
    // encoder's own buffer, the encoder reuses the objects it made at start-up, and the ring
    // writes into its pool. Only the two messages about refused pictures do.
    loop {
        let due = due(tick);
        if let Some(wait) = due.checked_sub(start.elapsed()) {
            thread::sleep(wait);
        }
        // The picture is made now, so now is what it is stamped with.
        let stamp = start.elapsed();
        let lateness = stamp.saturating_sub(due);

        let has_room = !is_refused || lock(&shared).ring.has_free_block();
        let stored = if has_room {
            if is_refused {
                // The pictures since the refused one were not encoded, so the next one cannot
                // be predicted from the one before it.
                encoder.request_keyframe();
            }
            // The number a picture carries is that of its turn, so a checker of the clip sees
            // every picture that was missed or refused. It wraps where its type does.
            pattern.draw(tick as u32, encoder.pixels());
            let encoded = encoder.encode()?;
            let mut shared = lock(&shared);
            shared.encoded += 1;
            Some(shared.ring.push(encoded.bitstream, stamp, encoded.is_idr))
        } else {
            None
        };

        match stored {
            Some(Ok(())) if is_refused => {
                eprintln!("replaytrace: recording again after {refused_pictures} pictures");
                is_refused = false;
                refused_pictures = 0;
            }
            Some(Ok(())) => {}
            Some(Err(ref error)) if !is_refused => {
                eprintln!("replaytrace: a picture was not stored: {error}; skipping pictures");
                is_refused = true;
                refused_pictures = 1;
            }
            Some(Err(_)) | None => refused_pictures += 1,
        }

        let next = following(tick, start.elapsed());
        let mut shared = lock(&shared);
        shared.skipped += u64::from(!matches!(stored, Some(Ok(()))));
        shared.missed += next - (tick + 1);
        shared.lateness = shared.lateness.max(lateness);
        drop(shared);
        tick = next;
    }
}

/// Carries out what clients ask on the socket, without end.
fn serve(listener: &Listener, mut saver: Saver, shared: &Mutex<Shared>) {
    loop {
        let stream = match listener.accept(saver.holds_until()) {
            Ok(Some(stream)) => stream,
            Ok(None) => {
                saver.let_go();
                continue;
            }
            Err(error) => {
                eprintln!("replaytrace: the control socket failed: {error}");
                thread::sleep(SOCKET_RETRY);
                continue;
            }
        };

        let reply = match control::read_request(&stream) {
            // A recorder that only looked whether this one runs.
            None => continue,
            Some(None) => Reply::Error("the request was not understood".to_owned()),
            Some(Some(Request::Save(seconds))) => {
                // The encoder waits for this lock at most as long as copying the index of the
                // ring takes. The file is written after the lock is let go.
                match saver.save(seconds, |tail| lock(shared).ring.tail(tail)) {
                    Ok(saved) => Reply::Saved(saved),
                    Err(error) => Reply::Error(error.to_string()),
                }
            }
            Some(Some(Request::Status)) => {
                let shared = lock(shared);
                Reply::Status(Status {
                    encoded: shared.encoded,
                    skipped: shared.skipped,
                    missed: shared.missed,
                    lateness: shared.lateness,
                    pictures: shared.ring.pictures() as u64,
                    span: shared.ring.span(),
                    blocks: shared.ring.blocks_in_use() as u64,
                })
            }
        };
        control::send_reply(&stream, &reply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_hour_of_pictures_when_the_last_is_scheduled_then_it_is_due_after_an_hour() {
        let pictures_per_hour = 3600 * u64::from(stream::FRAMES_PER_SECOND);

        assert_eq!(due(pictures_per_hour), Duration::from_secs(3600));
        assert_eq!(due(1), stream::FRAME_TIME);
    }

    #[test]
    fn given_a_picture_made_in_time_when_the_next_is_chosen_then_it_is_the_one_after() {
        let before_the_next_is_due = due(8) - Duration::from_millis(1);

        assert_eq!(following(7, before_the_next_is_due), 8);
        assert_eq!(following(7, due(8)), 8);
    }

    #[test]
    fn given_a_picture_that_took_three_turns_when_the_next_is_chosen_then_two_are_missed() {
        let during_the_tenth = due(10) + Duration::from_millis(1);

        let next = following(7, during_the_tenth);

        assert_eq!(next, 10);
        assert_eq!(next - (7 + 1), 2);
    }
}
