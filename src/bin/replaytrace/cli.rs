// SPDX-License-Identifier: MIT

//! The command line of `replaytrace`.

#![forbid(unsafe_code)]

use std::{
    ffi::OsString,
    path::PathBuf, //
};

use crate::{
    mp4,
    stream, //
};

/// What `replaytrace --help` prints.
pub(crate) const USAGE: &str = "\
Usage: replaytrace <command>

Commands:
  recorder --test-pattern
      Record until stopped and keep the last two minutes in memory. Games cannot be
      recorded yet, so the pictures are those of a test pattern.
  save [SECONDS]
      Have the recorder write the last SECONDS seconds to a file in
      ~/Videos/ReplayTrace. Without SECONDS it is the last 30, and saving again within
      4 seconds makes the same clip longer: one minute, then two.
  status
      Print how many pictures the recorder has encoded and how many it holds.
  check-encode [--seconds N] [--out FILE]
      Encode a test pattern on the GPU and write it as an MP4 file, to check that this
      machine can record. N is 10 unless given, FILE is replaytrace-check.mp4.
";

/// How long `check-encode` records when not told.
const DEFAULT_SECONDS: u32 = 10;
/// The longest `check-encode` records. The clip waits in memory until it is written, as it will
/// in the recorder, and ten minutes take 3.4 GB at the highest bitrate.
const MAX_SECONDS: u32 = 600;
// The file writer stops at a 32-bit box size, just under 4 GiB. A limit beyond what fits in one
// has to come with a writer for larger files.
const _: () = assert!(
    stream::max_bytes(MAX_SECONDS) <= mp4::MAX_SAMPLE_BYTES,
    "the longest clip does not fit in an MP4 file as `mp4` writes it"
);
/// Where `check-encode` writes when not told: a file in the current directory.
const DEFAULT_OUT: &str = "replaytrace-check.mp4";

/// What the user asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Print [`USAGE`].
    Help,
    /// Record until stopped.
    Recorder {
        /// Whether to record the test pattern.
        test_pattern: bool,
    },
    /// Have the recorder write a clip of this many seconds, or of the length it chooses.
    Save(Option<u32>),
    /// Print how the recording goes.
    Status,
    /// Encode the test pattern for `seconds` and write it to `out`.
    CheckEncode {
        /// Length of the clip.
        seconds: u32,
        /// The file to write.
        out: PathBuf,
    },
}

/// Reads a command from `arguments`, which are those after the program's name.
///
/// The error says what is wrong with them, in a form to show the user.
pub(crate) fn parse(mut arguments: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let command = arguments.next().ok_or("no command given")?;
    match command.to_str() {
        Some("recorder") => recorder(arguments),
        Some("save") => save(arguments),
        Some("status") => match arguments.next() {
            None => Ok(Command::Status),
            Some(extra) => Err(format!("status takes no argument, got {}", extra.display())),
        },
        Some("check-encode") => check_encode(arguments),
        Some("-h" | "--help" | "help") => Ok(Command::Help),
        _ => Err(format!("unknown command {}", command.display())),
    }
}

/// Reads the options of `recorder`.
fn recorder(options: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut test_pattern = false;
    for option in options {
        match option.to_str() {
            Some("--test-pattern") => test_pattern = true,
            _ => return Err(format!("unknown option {}", option.display())),
        }
    }
    Ok(Command::Recorder { test_pattern })
}

/// Reads the argument of `save`.
fn save(mut arguments: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let seconds = match arguments.next() {
        Some(seconds) => Some(
            seconds
                .to_str()
                .and_then(|text| text.parse().ok())
                .filter(|&seconds: &u32| seconds > 0)
                .ok_or("save takes a whole number of seconds above 0")?,
        ),
        None => None,
    };
    match arguments.next() {
        None => Ok(Command::Save(seconds)),
        Some(extra) => Err(format!("save takes one argument, got {}", extra.display())),
    }
}

/// Reads the options of `check-encode`.
fn check_encode(mut options: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let mut seconds = DEFAULT_SECONDS;
    let mut out = PathBuf::from(DEFAULT_OUT);

    while let Some(option) = options.next() {
        let mut value = || {
            options
                .next()
                .ok_or_else(|| format!("{} needs a value", option.display()))
        };
        match option.to_str() {
            Some("--seconds") => {
                seconds = value()?
                    .to_str()
                    .and_then(|text| text.parse().ok())
                    .filter(|seconds| (1..=MAX_SECONDS).contains(seconds))
                    .ok_or_else(|| {
                        format!("--seconds takes a whole number from 1 to {MAX_SECONDS}")
                    })?;
            }
            Some("--out") => out = PathBuf::from(value()?),
            _ => return Err(format!("unknown option {}", option.display())),
        }
    }

    Ok(Command::CheckEncode { seconds, out })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_words(words: &[&str]) -> Result<Command, String> {
        parse(words.iter().map(OsString::from))
    }

    #[test]
    fn given_no_options_when_check_encode_is_parsed_then_the_defaults_apply() {
        let command = parse_words(&["check-encode"]);

        assert_eq!(
            command,
            Ok(Command::CheckEncode {
                seconds: DEFAULT_SECONDS,
                out: PathBuf::from(DEFAULT_OUT),
            })
        );
    }

    #[test]
    fn given_both_options_when_check_encode_is_parsed_then_they_are_taken() {
        let command = parse_words(&["check-encode", "--out", "clip.mp4", "--seconds", "120"]);

        assert_eq!(
            command,
            Ok(Command::CheckEncode {
                seconds: 120,
                out: PathBuf::from("clip.mp4"),
            })
        );
    }

    #[test]
    fn given_a_length_outside_the_limits_when_parsed_then_the_command_is_refused() {
        for seconds in ["0", "601", "-1", "ten"] {
            assert!(parse_words(&["check-encode", "--seconds", seconds]).is_err());
        }
    }

    #[test]
    fn given_an_option_without_its_value_when_parsed_then_the_command_is_refused() {
        assert!(parse_words(&["check-encode", "--out"]).is_err());
    }

    #[test]
    fn given_an_unknown_command_or_option_when_parsed_then_it_is_refused() {
        assert!(parse_words(&["record"]).is_err());
        assert!(parse_words(&["check-encode", "--fast"]).is_err());
        assert!(parse_words(&["recorder", "--game"]).is_err());
        assert!(parse_words(&["status", "now"]).is_err());
        assert!(parse_words(&[]).is_err());
    }

    #[test]
    fn given_the_recorder_command_when_parsed_then_it_tells_whether_a_source_was_named() {
        assert_eq!(
            parse_words(&["recorder", "--test-pattern"]),
            Ok(Command::Recorder { test_pattern: true })
        );
        assert_eq!(
            parse_words(&["recorder"]),
            Ok(Command::Recorder {
                test_pattern: false
            })
        );
    }

    #[test]
    fn given_save_with_and_without_a_length_when_parsed_then_the_length_is_taken_if_there() {
        assert_eq!(parse_words(&["save"]), Ok(Command::Save(None)));
        assert_eq!(parse_words(&["save", "120"]), Ok(Command::Save(Some(120))));
    }

    #[test]
    fn given_save_with_a_length_that_is_no_number_above_zero_when_parsed_then_it_is_refused() {
        for seconds in ["0", "-5", "half", "1.5"] {
            assert!(parse_words(&["save", seconds]).is_err());
        }
        assert!(parse_words(&["save", "30", "60"]).is_err());
    }
}
