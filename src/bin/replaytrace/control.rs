// SPDX-License-Identifier: MIT

//! The control socket: how the commands reach the recorder.
//!
//! The recorder listens on a Unix stream socket, `replaytrace.sock` in `$XDG_RUNTIME_DIR`,
//! which only the user can reach. Nothing else is how the recorder is told what to do: it has
//! no signal handlers.
//!
//! # Protocol
//!
//! A client connects, sends one request and reads one reply. The recorder then closes the
//! connection. A request and a reply are each one line of text that ends in a line feed, with
//! single spaces between its fields. Numbers are decimal.
//!
//! Requests:
//!
//! - `save`: write a clip of the length the recorder chooses. Asked again within a few
//!   seconds, it writes a longer clip of the same moment to the same file.
//! - `save <seconds>`: write a clip of the last `seconds` seconds.
//! - `status`: say how the recording goes.
//!
//! Replies:
//!
//! - `saved <asked> <length> <pictures> <path>`: a clip was written. `asked` is the length
//!   that was asked for in seconds, `length` the length of the clip in milliseconds, `pictures`
//!   the number of pictures in it, and `path` the file, which is the rest of the line and may
//!   hold spaces.
//! - `status <encoded> <skipped> <missed> <lateness> <pictures> <span> <blocks>`: the pictures
//!   encoded so far, the pictures that were not stored for lack of room, the pictures that were
//!   not encoded because the one before took too long, the longest a picture started after it
//!   was due in microseconds, the pictures the recorder holds, the time they span in
//!   milliseconds, and the blocks of memory they lie in.
//! - `error <reason>`: the request was not carried out. The reason is the rest of the line.

#![forbid(unsafe_code)]

use core::{
    fmt,
    time::Duration, //
};
use std::{
    env,
    fs,
    io::{
        self,
        BufRead,
        BufReader,
        Read,
        Write, //
    },
    os::unix::net::{
        UnixListener,
        UnixStream, //
    },
    path::PathBuf,
    thread,
    time::Instant, //
};

/// The name of the socket in the user's runtime directory.
const SOCKET_NAME: &str = "replaytrace.sock";
/// The variable that names the user's runtime directory (XDG Base Directory Specification).
const RUNTIME_DIRECTORY: &str = "XDG_RUNTIME_DIR";

/// The most bytes of a line that are read. The longest reply is a path, and a path on Linux
/// has at most 4096 bytes (`PATH_MAX`).
const MAX_LINE_BYTES: u64 = 8192;
/// How long the recorder waits for the request of a client that has connected. A client sends
/// it at once, so one that has not by then never will.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
/// How often the recorder looks for a client while it also has a time to keep.
const ACCEPT_INTERVAL: Duration = Duration::from_millis(20);

/// Why the socket could not be used.
#[derive(Debug)]
pub(crate) enum Error {
    /// `XDG_RUNTIME_DIR` is not set, so there is no place for the socket.
    NoRuntimeDirectory,
    /// No recorder listens on the socket.
    NoRecorder,
    /// A recorder already listens on the socket.
    AlreadyRunning,
    /// The recorder closed the connection without a reply, or sent one that is none.
    NoReply,
    /// The socket failed.
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRuntimeDirectory => {
                write!(
                    formatter,
                    "{RUNTIME_DIRECTORY} is not set, so there is no socket"
                )
            }
            Self::NoRecorder => formatter.write_str("no recorder is running"),
            Self::AlreadyRunning => formatter.write_str("a recorder is already running"),
            Self::NoReply => formatter.write_str("the recorder did not answer"),
            Self::Io(error) => write!(formatter, "the control socket failed: {error}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What a client asks of the recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Request {
    /// Write a clip of this many seconds, or of the length the recorder chooses.
    Save(Option<u32>),
    /// Say how the recording goes.
    Status,
}

impl Request {
    /// Reads a request from a line without its line feed.
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split(' ');
        let request = match (fields.next()?, fields.next()) {
            ("save", None) => Self::Save(None),
            ("save", Some(seconds)) => Self::Save(Some(seconds.parse().ok()?)),
            ("status", None) => Self::Status,
            _ => return None,
        };
        fields.next().is_none().then_some(request)
    }
}

impl fmt::Display for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Save(None) => formatter.write_str("save"),
            Self::Save(Some(seconds)) => write!(formatter, "save {seconds}"),
            Self::Status => formatter.write_str("status"),
        }
    }
}

/// A clip that was written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Saved {
    /// The length that was asked for, in seconds.
    pub(crate) asked: u64,
    /// The length of the clip, to the millisecond.
    pub(crate) length: Duration,
    /// The number of pictures in it.
    pub(crate) pictures: u64,
    /// The file.
    pub(crate) path: String,
}

/// How the recording goes.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Status {
    /// Pictures encoded since the recorder started.
    pub(crate) encoded: u64,
    /// Pictures that were not stored because there was no room for them.
    pub(crate) skipped: u64,
    /// Pictures that were not encoded because the one before took longer than its turn.
    pub(crate) missed: u64,
    /// The longest a picture started after it was due, to the microsecond.
    pub(crate) lateness: Duration,
    /// Pictures the recorder holds.
    pub(crate) pictures: u64,
    /// The time from the first of them to the last, to the millisecond.
    pub(crate) span: Duration,
    /// Blocks of memory they lie in.
    pub(crate) blocks: u64,
}

/// What the recorder answers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    /// A clip was written.
    Saved(Saved),
    /// How the recording goes.
    Status(Status),
    /// The request was not carried out, for this reason.
    Error(String),
}

impl Reply {
    /// Reads a reply from a line without its line feed.
    fn parse(line: &str) -> Option<Self> {
        let (kind, rest) = line.split_once(' ')?;
        match kind {
            "saved" => {
                let mut fields = rest.splitn(4, ' ');
                Some(Self::Saved(Saved {
                    asked: fields.next()?.parse().ok()?,
                    length: Duration::from_millis(fields.next()?.parse().ok()?),
                    pictures: fields.next()?.parse().ok()?,
                    path: fields.next()?.to_owned(),
                }))
            }
            "status" => {
                let mut fields = rest.split(' ').map(|field| field.parse::<u64>().ok());
                let status = Status {
                    encoded: fields.next()??,
                    skipped: fields.next()??,
                    missed: fields.next()??,
                    lateness: Duration::from_micros(fields.next()??),
                    pictures: fields.next()??,
                    span: Duration::from_millis(fields.next()??),
                    blocks: fields.next()??,
                };
                fields.next().is_none().then_some(Self::Status(status))
            }
            "error" => Some(Self::Error(rest.to_owned())),
            _ => None,
        }
    }
}

impl fmt::Display for Reply {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Saved(saved) => write!(
                formatter,
                "saved {} {} {} {}",
                saved.asked,
                saved.length.as_millis(),
                saved.pictures,
                saved.path
            ),
            Self::Status(status) => write!(
                formatter,
                "status {} {} {} {} {} {} {}",
                status.encoded,
                status.skipped,
                status.missed,
                status.lateness.as_micros(),
                status.pictures,
                status.span.as_millis(),
                status.blocks
            ),
            Self::Error(reason) => write!(formatter, "error {reason}"),
        }
    }
}

/// Returns where the socket is.
pub(crate) fn socket_path() -> Result<PathBuf, Error> {
    let directory = env::var_os(RUNTIME_DIRECTORY).ok_or(Error::NoRuntimeDirectory)?;
    Ok(PathBuf::from(directory).join(SOCKET_NAME))
}

/// Reads one line from `stream`, without its line feed. `None` means that the other side sent
/// no whole line.
fn read_line(stream: &UnixStream) -> Option<String> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_LINE_BYTES))
        .read_line(&mut line)
        .ok()?;
    line.strip_suffix('\n').map(str::to_owned)
}

/// Sends `request` to the recorder and returns its reply.
pub(crate) fn ask(request: Request) -> Result<Reply, Error> {
    // Without a recorder there is no socket file, or one that a killed recorder left, which
    // refuses the connection.
    let mut stream = UnixStream::connect(socket_path()?).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Error::NoRecorder,
        _ => Error::Io(error),
    })?;
    writeln!(stream, "{request}")?;
    read_line(&stream)
        .and_then(|line| Reply::parse(&line))
        .ok_or(Error::NoReply)
}

/// The recorder's end of the socket.
pub(crate) struct Listener {
    /// The socket.
    listener: UnixListener,
    /// Its file, which this recorder created.
    path: PathBuf,
}

impl Listener {
    /// Creates the socket, unless a recorder already listens on it.
    ///
    /// A recorder that was killed leaves its socket file behind. Nothing answers on such a
    /// file, which is how it is told from the socket of a recorder that runs, and it is
    /// replaced.
    pub(crate) fn bind() -> Result<Self, Error> {
        let path = socket_path()?;
        let listener = match UnixListener::bind(&path) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                if UnixStream::connect(&path).is_ok() {
                    return Err(Error::AlreadyRunning);
                }
                fs::remove_file(&path)?;
                UnixListener::bind(&path)?
            }
            listener => listener?,
        };
        Ok(Self { listener, path })
    }

    /// Returns the file of the socket.
    pub(crate) fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Waits for a client, until `deadline` if there is one. `None` means that the deadline
    /// came first.
    pub(crate) fn accept(&self, deadline: Option<Instant>) -> io::Result<Option<UnixStream>> {
        let Some(deadline) = deadline else {
            return self.listener.accept().map(|(stream, _)| Some(stream));
        };

        // The standard library has no accept that gives up after a while, so the socket is
        // asked again and again for as long as there is a deadline.
        self.listener.set_nonblocking(true)?;
        let accepted = loop {
            match self.listener.accept() {
                Ok((stream, _)) => break Ok(Some(stream)),
                Err(error) if error.kind() != io::ErrorKind::WouldBlock => break Err(error),
                Err(_) if Instant::now() >= deadline => break Ok(None),
                Err(_) => thread::sleep(ACCEPT_INTERVAL),
            }
        };
        self.listener.set_nonblocking(false)?;

        if let Ok(Some(stream)) = &accepted {
            stream.set_nonblocking(false)?;
        }
        accepted
    }
}

/// Reads the request of the client on `stream`.
///
/// `None` means that the client sent none, as a recorder does that only looks whether another
/// one runs. `Some(None)` means that it sent something that is no request.
pub(crate) fn read_request(stream: &UnixStream) -> Option<Option<Request>> {
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).ok()?;
    read_line(stream).map(|line| Request::parse(&line))
}

/// Sends `reply` to the client on `stream`. A client that has gone away gets none, which is
/// its own business.
pub(crate) fn send_reply(mut stream: &UnixStream, reply: &Reply) {
    let _ = writeln!(stream, "{reply}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_each_request_when_written_and_read_back_then_it_is_the_same() {
        for request in [
            Request::Save(None),
            Request::Save(Some(120)),
            Request::Status,
        ] {
            assert_eq!(Request::parse(&request.to_string()), Some(request));
        }
    }

    #[test]
    fn given_a_line_that_is_no_request_when_read_then_it_is_refused() {
        for line in [
            "",
            "stop",
            "save ten",
            "save -1",
            "save 30 60",
            "status now",
            " save",
        ] {
            assert_eq!(Request::parse(line), None, "{line:?}");
        }
    }

    #[test]
    fn given_a_saved_clip_whose_path_has_spaces_when_the_reply_is_read_back_then_it_is_whole() {
        let reply = Reply::Saved(Saved {
            asked: 30,
            length: Duration::from_millis(30_517),
            pictures: 1831,
            path: "/home/user/Videos/ReplayTrace/Test pattern/2026-03-07 09.05.00.mp4".to_owned(),
        });

        let line = reply.to_string();

        assert_eq!(
            line,
            "saved 30 30517 1831 /home/user/Videos/ReplayTrace/Test pattern/2026-03-07 09.05.00.mp4"
        );
        assert_eq!(Reply::parse(&line), Some(reply));
    }

    #[test]
    fn given_a_status_and_an_error_when_the_replies_are_read_back_then_they_are_the_same() {
        let status = Reply::Status(Status {
            encoded: 216_000,
            skipped: 2,
            missed: 1,
            lateness: Duration::from_micros(310),
            pictures: 7320,
            span: Duration::from_millis(121_983),
            blocks: 57,
        });
        let error = Reply::Error("No space left on device (os error 28)".to_owned());

        assert_eq!(status.to_string(), "status 216000 2 1 310 7320 121983 57");
        assert_eq!(Reply::parse(&status.to_string()), Some(status));
        assert_eq!(Reply::parse(&error.to_string()), Some(error));
    }

    #[test]
    fn given_a_line_that_is_no_reply_when_read_then_it_is_refused() {
        for line in [
            "",
            "saved",
            "saved 30 30517 1831",
            "status 1 2 3",
            "ok fine",
        ] {
            assert_eq!(Reply::parse(line), None, "{line:?}");
        }
    }
}
