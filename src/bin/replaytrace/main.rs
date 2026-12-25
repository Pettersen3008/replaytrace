// SPDX-License-Identifier: MIT

//! The `replaytrace` command: an instant-replay recorder for Vulkan games.
//!
//! So far it has one command, `replaytrace check-encode`, which encodes a test pattern to H.264
//! on the GPU with Vulkan Video and writes it as an MP4 file. It proves that the machine can
//! record, and it is the first piece of the recorder: the encoder and the file writer are the
//! ones the recorder will use.
//!
//! # Structure
//!
//! - `check_encode`: the command. Forbids `unsafe`.
//! - `cli`: the command line. Forbids `unsafe`.
//! - `h264`: finding NAL units in a byte stream and repacking them. Forbids `unsafe`.
//! - `localtime`: the local time of day, by the one `unsafe` call outside `vulkan`.
//! - `mp4`: the file writer. Forbids `unsafe`.
//! - `output`: clip files, their names and how they are written whole. Forbids `unsafe`.
//! - `pattern`: the test pattern. Forbids `unsafe`.
//! - `ring`: the encoded video, held in memory that is reserved once. Forbids `unsafe`.
//! - `stream`: the properties of the video stream. Forbids `unsafe`.
//! - `vulkan`: the GPU and the encoder. All other `unsafe` code lives there.

#![deny(unsafe_code)]

mod check_encode;
mod cli;
mod h264;
mod localtime;
mod mp4;
mod output;
mod pattern;
mod ring;
mod stream;
mod vulkan;

use std::{
    env,
    process::ExitCode, //
};

use cli::Command;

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
        Command::CheckEncode { seconds, out } => check_encode::run(seconds, &out),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("replaytrace: {error}");
            ExitCode::FAILURE
        }
    }
}
