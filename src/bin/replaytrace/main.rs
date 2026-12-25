// SPDX-License-Identifier: MIT

//! The `replaytrace` command: an instant-replay recorder for Vulkan games.
//!
//! # Structure
//!
//! - `cli`: the command line. Forbids `unsafe`.
//! - `clip`: the encoded video, held in memory until it is written. Forbids `unsafe`.
//! - `h264`: finding NAL units in a byte stream and repacking them. Forbids `unsafe`.
//! - `mp4`: the file writer. Forbids `unsafe`.
//! - `pattern`: the test pattern. Forbids `unsafe`.
//! - `stream`: the properties of the video stream. Forbids `unsafe`.
//! - `vulkan`: the GPU and the encoder. All `unsafe` code lives there.

#![deny(unsafe_code)]

mod cli;
mod clip;
mod h264;
mod mp4;
mod pattern;
mod stream;
mod vulkan;

use std::{
    env,
    process::ExitCode, //
};

use cli::Command;

fn main() -> ExitCode {
    match cli::parse(env::args_os().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::CheckEncode { .. }) => {
            eprintln!("replaytrace: check-encode is not built yet");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("replaytrace: {error}\n\n{}", cli::USAGE);
            ExitCode::FAILURE
        }
    }
}
