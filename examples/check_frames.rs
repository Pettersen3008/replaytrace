// SPDX-License-Identifier: MIT

//! Checks that a clip of the test pattern holds every picture once and in order.
//!
//! `replaytrace` draws a number into each picture of the test pattern. This program has the
//! installed `ffmpeg` decode a clip of it, reads the numbers back, and reports the ones that
//! are missing, repeated or out of order:
//!
//! ```sh
//! cargo run --release --example check_frames -- replaytrace-check.mp4 600
//! ```
//!
//! A clip may start with any number, as one saved from the recorder does: the pictures after
//! the first have to carry the numbers that follow its own. A picture carries 16 bits, so the
//! number after 65535 is 0, which a recorder reaches every 18 minutes, and that is in order
//! too.
//!
//! The second argument is the number of pictures the clip should hold. Without it the clip is
//! checked up to the last number found in it. The program exits with a failure if the clip is
//! not as it should be, or cannot be decoded.

#![forbid(unsafe_code)]
#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "a development tool may panic"
)]

#[path = "../src/bin/replaytrace/pattern/code.rs"]
mod code;
#[path = "../src/bin/replaytrace/stream.rs"]
#[allow(dead_code, reason = "only the size of a picture is of interest here")]
mod stream;

use std::{
    env,
    io::{
        self,
        Read, //
    },
    process::{
        Command,
        ExitCode,
        Stdio, //
    },
};

/// How many numbers of each kind of fault are printed. A clip that is wrong altogether has
/// thousands, and the first few say as much as all of them.
const SHOWN_PER_FAULT: usize = 10;

/// How many numbers a picture can carry. The picture after the one with the highest number
/// carries 0 again.
const NUMBERS: i64 = 1 << code::BITS;

/// Returns how many pictures after the one that carries `expected` the picture with `number`
/// comes, negative if it comes before.
///
/// A number says where its picture belongs only up to a multiple of [`NUMBERS`]. The place
/// nearest to the expected one is taken, which is the right one unless more than nine minutes
/// of pictures are missing in one piece.
fn pictures_after(number: u32, expected: i64) -> i64 {
    let after = (i64::from(number) - expected).rem_euclid(NUMBERS);
    if after < NUMBERS / 2 {
        after
    } else {
        after - NUMBERS
    }
}

/// Returns the number the picture at `place` carries in a clip whose first picture carries
/// `first`.
fn number_at(first: i64, place: i64) -> u32 {
    // The remainder is below `NUMBERS`, which fits.
    (first + place).rem_euclid(NUMBERS) as u32
}

/// What is wrong with the pictures of a clip.
#[derive(Debug, Default, PartialEq, Eq)]
struct Faults {
    /// Positions of the pictures no number could be read from, counted from 0.
    unreadable: Vec<usize>,
    /// Numbers that were expected and are on no picture, in the order of their pictures.
    missing: Vec<u32>,
    /// Numbers that are on more than one picture, once for each picture after the first.
    repeated: Vec<u32>,
    /// Numbers that come after a later number, or that no picture of the clip should have.
    out_of_order: Vec<u32>,
}

impl Faults {
    /// Finds the faults in `numbers`, the numbers read from the pictures of a clip in the order
    /// they are shown, with `None` for a picture without one.
    ///
    /// The clip should hold `expected_count` pictures whose numbers follow one another from
    /// that of the first picture. If the count is `None`, it should hold every number from the
    /// first to the last one found in it.
    fn find(numbers: &[Option<u32>], expected_count: Option<u32>) -> Self {
        // A place is where a picture belongs in the clip, counted from 0. A picture that sits
        // at its place carries the number of the first picture plus that place.
        let places = 0_i64..;
        // The first number that can be read says what the first picture carries, if the
        // pictures before it, which are reported as unreadable, are in order.
        let first = places
            .clone()
            .zip(numbers)
            .find_map(|(position, number)| Some(i64::from((*number)?) - position))
            .unwrap_or(0);
        let place_of =
            |position: i64, number: u32| position + pictures_after(number, first + position);

        let last_place = places
            .clone()
            .zip(numbers)
            .filter_map(|(position, number)| Some(place_of(position, (*number)?)))
            .max();
        let count = expected_count.map_or_else(
            || last_place.map_or(0, |last_place| last_place + 1),
            i64::from,
        );

        let mut faults = Self::default();
        let mut seen = vec![false; usize::try_from(count).unwrap_or(0)];
        let mut latest = None;
        for (position, &number) in numbers.iter().enumerate() {
            let Some(number) = number else {
                faults.unreadable.push(position);
                continue;
            };
            let place = place_of(position as i64, number);
            let slot = usize::try_from(place)
                .ok()
                .and_then(|place| seen.get_mut(place));
            match slot {
                Some(seen) if *seen => faults.repeated.push(number),
                Some(seen) => {
                    *seen = true;
                    if latest.is_some_and(|latest| place < latest) {
                        faults.out_of_order.push(number);
                    }
                }
                None => faults.out_of_order.push(number),
            }
            latest = latest.max(Some(place));
        }
        faults.missing = places
            .zip(seen)
            .filter(|&(_, seen)| !seen)
            .map(|(place, _)| number_at(first, place))
            .collect();
        faults
    }

    /// Tells whether nothing is wrong.
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Decodes `file` with `ffmpeg` and returns the number read from each of its pictures.
fn read_numbers(file: &str) -> io::Result<Vec<Option<u32>>> {
    let width = stream::WIDTH as usize;
    // Only the luma of the rows that hold the number is needed. `extractplanes` hands it over
    // as it was decoded, where a conversion to grey would rescale it. `passthrough` keeps
    // ffmpeg from repeating or dropping pictures to even out their timestamps, which would
    // hide the faults this program looks for.
    let filter = format!("crop={width}:{}:0:0,extractplanes=y", code::HEIGHT);
    let mut ffmpeg = Command::new("ffmpeg")
        .args(["-v", "error", "-i", file, "-map", "0:v:0", "-vf", &filter])
        .args(["-fps_mode", "passthrough", "-f", "rawvideo", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut pictures = ffmpeg
        .stdout
        .take()
        .expect("the output was asked to be piped");

    let mut numbers = Vec::new();
    let mut luma = vec![0; width * code::HEIGHT];
    loop {
        match pictures.read_exact(&mut luma) {
            Ok(()) => numbers.push(code::read(&luma, width)),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
    }

    if ffmpeg.wait()?.success() {
        Ok(numbers)
    } else {
        Err(io::Error::other("ffmpeg could not decode the clip"))
    }
}

/// Prints one kind of fault, if there is any of it.
fn report<T: ToString>(what: &str, faults: &[T]) {
    if faults.is_empty() {
        return;
    }
    let shown: Vec<String> = faults
        .iter()
        .take(SHOWN_PER_FAULT)
        .map(T::to_string)
        .collect();
    let more = if faults.len() > shown.len() {
        ", ..."
    } else {
        ""
    };
    println!("  {what} ({}): {}{more}", faults.len(), shown.join(", "));
}

fn main() -> ExitCode {
    let mut arguments = env::args().skip(1);
    let (Some(file), expected_count) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: check_frames FILE [PICTURES]");
        return ExitCode::FAILURE;
    };
    let expected_count = match expected_count.map(|count| count.parse::<u32>()) {
        Some(Ok(count)) => Some(count),
        Some(Err(error)) => {
            eprintln!("check_frames: the number of pictures: {error}");
            return ExitCode::FAILURE;
        }
        None => None,
    };

    let numbers = match read_numbers(&file) {
        Ok(numbers) => numbers,
        Err(error) => {
            eprintln!("check_frames: {file}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let faults = Faults::find(&numbers, expected_count);
    // Without faults every picture has a number, so a clip with pictures has these two.
    if let (true, Some(Some(first)), Some(Some(last))) =
        (faults.is_empty(), numbers.first(), numbers.last())
    {
        println!(
            "{file}: {} pictures, numbered {first} to {last}, each once and in order",
            numbers.len()
        );
        return ExitCode::SUCCESS;
    }

    println!("{file}: {} pictures, not as they should be", numbers.len());
    report("positions without a readable number", &faults.unreadable);
    report("missing numbers", &faults.missing);
    report("repeated numbers", &faults.repeated);
    report("numbers out of order", &faults.out_of_order);
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the numbers of a clip whose pictures carry `numbers`.
    fn clip(numbers: &[u32]) -> Vec<Option<u32>> {
        numbers.iter().copied().map(Some).collect()
    }

    #[test]
    fn given_every_number_once_and_in_order_when_checked_then_nothing_is_wrong() {
        let faults = Faults::find(&clip(&[0, 1, 2, 3]), Some(4));

        assert!(faults.is_empty());
    }

    #[test]
    fn given_a_dropped_picture_when_checked_then_its_number_is_missing() {
        let faults = Faults::find(&clip(&[0, 1, 3]), None);

        assert_eq!(faults.missing, [2]);
        assert!(faults.repeated.is_empty() && faults.out_of_order.is_empty());
    }

    #[test]
    fn given_a_clip_that_ends_early_when_checked_against_a_count_then_the_rest_is_missing() {
        let faults = Faults::find(&clip(&[0, 1]), Some(4));

        assert_eq!(faults.missing, [2, 3]);
    }

    #[test]
    fn given_a_picture_shown_twice_when_checked_then_its_number_is_repeated() {
        let faults = Faults::find(&clip(&[0, 1, 1, 2]), None);

        assert_eq!(faults.repeated, [1]);
        assert!(faults.missing.is_empty() && faults.out_of_order.is_empty());
    }

    #[test]
    fn given_two_pictures_swapped_when_checked_then_the_later_one_is_out_of_order() {
        let faults = Faults::find(&clip(&[0, 2, 1, 3]), None);

        assert_eq!(faults.out_of_order, [1]);
        assert!(faults.missing.is_empty() && faults.repeated.is_empty());
    }

    #[test]
    fn given_a_number_beyond_the_expected_count_when_checked_then_it_is_out_of_order() {
        let faults = Faults::find(&clip(&[0, 1, 7]), Some(2));

        assert_eq!(faults.out_of_order, [7]);
    }

    #[test]
    fn given_a_picture_without_a_number_when_checked_then_its_position_is_reported() {
        let faults = Faults::find(&[Some(0), None, Some(2)], None);

        assert_eq!(faults.unreadable, [1]);
        assert_eq!(faults.missing, [1]);
        assert!(faults.repeated.is_empty() && faults.out_of_order.is_empty());
    }

    #[test]
    fn given_a_clip_that_starts_at_any_number_when_checked_then_nothing_is_wrong() {
        let faults = Faults::find(&clip(&[4711, 4712, 4713]), Some(3));

        assert!(faults.is_empty());
    }

    #[test]
    fn given_a_clip_that_starts_at_any_number_when_a_picture_is_dropped_then_it_is_missing() {
        let faults = Faults::find(&clip(&[4711, 4713, 4714]), None);

        assert_eq!(faults.missing, [4712]);
        assert!(faults.repeated.is_empty() && faults.out_of_order.is_empty());
    }

    #[test]
    fn given_numbers_that_start_over_after_the_highest_when_checked_then_nothing_is_wrong() {
        let faults = Faults::find(&clip(&[65534, 65535, 0, 1]), Some(4));

        assert!(faults.is_empty());
    }

    #[test]
    fn given_a_picture_dropped_where_the_numbers_start_over_when_checked_then_it_is_missing() {
        let faults = Faults::find(&clip(&[65534, 65535, 1, 2]), None);

        assert_eq!(faults.missing, [0]);
        assert!(faults.repeated.is_empty() && faults.out_of_order.is_empty());
    }

    #[test]
    fn given_a_clip_longer_than_all_the_numbers_when_checked_then_nothing_is_wrong() {
        // Twice around: every number is on two pictures, a full round apart, and none of them
        // is a repeat.
        let twice_around: Vec<u32> = (0..2 * 65536 + 10)
            .map(|place| (place + 300) % 65536)
            .collect();

        let faults = Faults::find(&clip(&twice_around), None);

        assert!(faults.is_empty());
    }

    #[test]
    fn given_a_clip_whose_first_picture_has_no_number_when_checked_then_the_rest_is_in_order() {
        let faults = Faults::find(&[None, Some(8), Some(9)], Some(3));

        assert_eq!(faults.unreadable, [0]);
        assert_eq!(faults.missing, [7]);
        assert!(faults.repeated.is_empty() && faults.out_of_order.is_empty());
    }
}
