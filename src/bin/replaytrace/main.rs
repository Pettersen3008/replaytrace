// SPDX-License-Identifier: MIT

//! The `replaytrace` command: an instant-replay recorder for Vulkan games.
//!
//! `replaytrace recorder` encodes pictures on the GPU with Vulkan Video and keeps the newest
//! two minutes in memory. `replaytrace save` has it write the end of them as an MP4 file.
//! Games are not captured yet: the pictures are those of a test pattern.
//! `replaytrace check-encode` encodes the pattern straight to a file, to prove that a machine
//! can record.
//!
//! # Structure
//!
//! - `check_encode`: the `check-encode` command.
//! - `cli`: the command line.
//! - `client`: the `save` and `status` commands, which ask the recorder.
//! - `control`: the socket between the commands and the recorder, and what is said on it.
//! - `h264`: finding NAL units in a byte stream and repacking them.
//! - `localtime`: the local time of day, from the C library.
//! - `mp4`: the file writer.
//! - `output`: clip files, their names and how they are written whole.
//! - `pattern`: the test pattern.
//! - `recorder`: the `recorder` command.
//! - `ring`: the encoded video, held in memory that is reserved once.
//! - `save`: cutting a clip from the ring and writing it.
//! - `stream`: the properties of the video stream.
//! - `vulkan`: the GPU and the encoder.
//!
//! `unsafe` code is in `vulkan`, where it talks to the GPU, and in `localtime`, where it calls
//! one function of the C library. Every other module forbids it.

#![deny(unsafe_code)]

mod check_encode;
mod cli;
mod client;
mod control;
mod h264;
mod localtime;
mod mp4;
mod output;
mod pattern;
mod recorder;
mod ring;
mod save;
mod stream;
mod vulkan;

use std::{
    env,
    process::ExitCode, //
};

use cli::Command;
use control::Request;

/// Returns the one line an error of a command is reported with.
fn in_words(error: impl ToString) -> String {
    error.to_string()
}

fn main() -> ExitCode {
    let command = match cli::parse(env::args_os().skip(1)) {
        Ok(command) => command,
        Err(error) => {
            eprintln!("replaytrace: {error}\n\n{}", cli::USAGE);
            return ExitCode::FAILURE;
        }
    };

    let result = match command {
        Command::Help => {
            print!("{}", cli::USAGE);
            Ok(())
        }
        Command::Recorder { test_pattern } => recorder::run(test_pattern).map_err(in_words),
        Command::Save(seconds) => client::run(Request::Save(seconds)).map_err(in_words),
        Command::Status => client::run(Request::Status).map_err(in_words),
        Command::CheckEncode { seconds, out } => check_encode::run(seconds, &out).map_err(in_words),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            eprintln!("replaytrace: {reason}");
            ExitCode::FAILURE
        }
    }
}
