// SPDX-License-Identifier: MIT

//! The `replaytrace` command: an instant-replay recorder for Vulkan games.
//!
//! # Structure
//!
//! - `cli`: the command line. Forbids `unsafe`.

#![deny(unsafe_code)]

mod cli;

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
