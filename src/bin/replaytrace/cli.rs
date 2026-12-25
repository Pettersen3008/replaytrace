// SPDX-License-Identifier: MIT

//! The command line of `replaytrace`.

#![forbid(unsafe_code)]

use std::{
    ffi::OsString,
    path::PathBuf, //
};

use crate::{
    check_encode,
    mp4, //
};

/// What `replaytrace --help` prints.
pub(crate) const USAGE: &str = "\
Usage: replaytrace <command>

Commands:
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
    check_encode::clip_bytes(MAX_SECONDS) <= mp4::MAX_SAMPLE_BYTES,
    "the longest clip does not fit in an MP4 file as `mp4` writes it"
);
/// Where `check-encode` writes when not told: a file in the current directory.
const DEFAULT_OUT: &str = "replaytrace-check.mp4";

/// What the user asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Print [`USAGE`].
    Help,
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
        Some("check-encode") => check_encode(arguments),
        Some("-h" | "--help" | "help") => Ok(Command::Help),
        _ => Err(format!("unknown command {}", command.display())),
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
        assert!(parse_words(&[]).is_err());
    }
}
