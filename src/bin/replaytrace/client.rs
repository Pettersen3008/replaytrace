// SPDX-License-Identifier: MIT

//! `replaytrace save` and `replaytrace status`: ask the recorder and print what it answers.

#![forbid(unsafe_code)]

use core::fmt;

use crate::control::{
    self,
    Reply,
    Request, //
};

/// Microseconds in a millisecond, for printing a short time in the unit people read it in.
const MICROS_PER_MILLI: f64 = 1000.0;

/// Why a command did not get what it asked for.
#[derive(Debug)]
pub(crate) enum Error {
    /// The recorder could not be asked.
    Control(control::Error),
    /// The recorder did not carry out the request, for the reason it gives.
    Refused(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Control(error) => error.fmt(formatter),
            Self::Refused(reason) => formatter.write_str(reason),
        }
    }
}

/// Sends `request` to the recorder and prints its answer.
pub(crate) fn run(request: Request) -> Result<(), Error> {
    match control::ask(request).map_err(Error::Control)? {
        Reply::Saved(saved) => {
            let length = saved.length.as_secs_f64();
            // A clip that is shorter than was asked for is all the recorder held.
            let shortfall = if saved.length.as_secs() < saved.asked {
                format!(
                    ": the recorder holds no more of the {} s asked for",
                    saved.asked
                )
            } else {
                String::new()
            };
            println!(
                "saved {length:.1} s, {} pictures, to {}{shortfall}",
                saved.pictures, saved.path
            );
            Ok(())
        }
        Reply::Status(status) => {
            println!(
                "{} pictures encoded, {} skipped, {} missed, at most {:.3} ms late; \
                 holding {} pictures over {:.1} s in {} blocks",
                status.encoded,
                status.skipped,
                status.missed,
                status.lateness.as_micros() as f64 / MICROS_PER_MILLI,
                status.pictures,
                status.span.as_secs_f64(),
                status.blocks
            );
            Ok(())
        }
        Reply::Error(reason) => Err(Error::Refused(reason)),
    }
}
