// SPDX-License-Identifier: MIT

//! Checks that a clip of the test pattern holds every picture once and in order.
//!
//! `replaytrace check-encode` draws a number into each picture. This program has the installed
//! `ffmpeg` decode the clip, reads the numbers back, and reports the ones that are missing,
//! repeated or out of order:
//!
//! ```sh
//! cargo run --release --example check_frames -- replaytrace-check.mp4 600
//! ```
//!
//! The second argument is the number of pictures the clip should hold. Without it the clip is
//! checked up to the highest number found in it. The program exits with a failure if the clip
//! is not as it should be, or cannot be decoded.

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

/// What is wrong with the pictures of a clip.
#[derive(Debug, Default, PartialEq, Eq)]
struct Faults {
    /// Positions of the pictures no number could be read from, counted from 0.
    unreadable: Vec<usize>,
    /// Numbers that were expected and are on no picture, in rising order.
    missing: Vec<u32>,
    /// Numbers that are on more than one picture, once for each picture after the first.
    repeated: Vec<u32>,
    /// Numbers that come after a higher number, or that no picture should have.
    out_of_order: Vec<u32>,
}

impl Faults {
    /// Finds the faults in `numbers`, the numbers read from the pictures of a clip in the order
    /// they are shown, with `None` for a picture without one.
    ///
    /// The clip should hold the numbers below `expected_count` in rising order. If that is
    /// `None`, it should hold every number up to the highest one in it.
    fn find(numbers: &[Option<u32>], expected_count: Option<u32>) -> Self {
        let highest = numbers.iter().flatten().max();
        let count = expected_count.unwrap_or_else(|| highest.map_or(0, |highest| highest + 1));

        let mut faults = Self::default();
        let mut seen = vec![false; count as usize];
        let mut last = None;
        for (position, &number) in numbers.iter().enumerate() {
            let Some(number) = number else {
                faults.unreadable.push(position);
                continue;
            };
            match seen.get_mut(number as usize) {
                Some(seen) if *seen => faults.repeated.push(number),
                Some(seen) => {
                    *seen = true;
                    if last.is_some_and(|last| number < last) {
                        faults.out_of_order.push(number);
                    }
                }
                None => faults.out_of_order.push(number),
            }
            last = last.max(Some(number));
        }
        faults.missing = (0..count)
            .zip(seen)
            .filter(|&(_, seen)| !seen)
            .map(|(number, _)| number)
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
    if faults.is_empty() && !numbers.is_empty() {
        println!(
            "{file}: {} pictures, numbered 0 to {}, each once and in order",
            numbers.len(),
            numbers.len() - 1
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
        let faults = Faults::find(&[Some(0), None, Some(1)], None);

        assert_eq!(faults.unreadable, [1]);
    }
}
