// SPDX-License-Identifier: MIT

//! Clip files: where they go, what they are called, and how one is written so that it is
//! either whole or not there.

#![forbid(unsafe_code)]

use std::{
    env,
    ffi::OsString,
    fs::{
        self,
        File, //
    },
    io,
    path::{
        Path,
        PathBuf, //
    },
};

use crate::{
    localtime::LocalTime,
    mp4::{
        self,
        Track, //
    },
};

/// The variable that names the user's home directory.
const HOME_DIRECTORY: &str = "HOME";
/// The directory of a user's videos, in their home directory. It is the default of
/// `XDG_VIDEOS_DIR` in the XDG user directories. Reading what the user set it to waits for the
/// settings file.
const VIDEOS_DIRECTORY: &str = "Videos";
/// The directory of this program's clips among the videos.
const CLIPS_DIRECTORY: &str = "ReplayTrace";
/// What the name of a clip file ends in.
const EXTENSION: &str = "mp4";

/// What the name of a file starts with while it is being written. The dot hides it from file
/// managers, which would show half a clip otherwise.
const PARTIAL_PREFIX: &str = ".";
/// What the name of a file ends in while it is being written.
const PARTIAL_SUFFIX: &str = ".part";

/// Returns where the clip of `source` that was saved at `time` goes, and creates the directory
/// for it: `~/Videos/ReplayTrace/<source>/<date> <time>.mp4`.
///
/// The time is written with dots, because a colon is not allowed in a file name on the file
/// systems of Windows, where clips end up when they are shared.
#[expect(dead_code, reason = "for saving, which a later commit adds")]
pub(crate) fn clip_path(source: &str, time: LocalTime) -> io::Result<PathBuf> {
    let home = env::var_os(HOME_DIRECTORY)
        .ok_or_else(|| io::Error::other(format!("{HOME_DIRECTORY} is not set")))?;
    let mut path = PathBuf::from(home);
    path.extend([VIDEOS_DIRECTORY, CLIPS_DIRECTORY, source]);
    fs::create_dir_all(&path)?;

    path.push(file_name(time));
    Ok(path)
}

/// Returns the name of a clip saved at `time`.
fn file_name(time: LocalTime) -> String {
    let LocalTime {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = time;
    format!("{year:04}-{month:02}-{day:02} {hour:02}.{minute:02}.{second:02}.{EXTENSION}")
}

/// A clip file that is being written.
///
/// The clip goes to a file of another name in the same directory, which takes the clip's name
/// once it is complete and on the disk. So the name of a clip never stands for half a file, and
/// a clip that was there before is replaced whole or not at all.
///
/// # Invariants
///
/// `partial` is a file this value created, in the directory of `path`. It is there until the
/// value is finished or dropped.
pub(crate) struct Pending {
    /// The file being written.
    file: File,
    /// Its name for now.
    partial: PathBuf,
    /// The name of the clip.
    path: PathBuf,
}

impl Pending {
    /// Starts the file of the clip `path`. An error means that the clip cannot be written
    /// there.
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::other("the path names no file"))?;
        let mut partial_name = OsString::from(PARTIAL_PREFIX);
        partial_name.push(name);
        partial_name.push(PARTIAL_SUFFIX);
        let partial = path.with_file_name(partial_name);

        // A file of this name can only be what an earlier save left when it was killed, so it
        // is written over.
        let file = File::create(&partial)?;
        // INVARIANT: The file was created just now, next to `path`.
        Ok(Self {
            file,
            partial,
            path: path.to_owned(),
        })
    }

    /// Writes `track` and gives the file its name. On an error no file is left, and a clip
    /// that had the name before is as it was.
    pub(crate) fn finish(mut self, track: &Track<'_>) -> io::Result<()> {
        mp4::write(track, &mut self.file)?;
        // Before the clip gets its name, so that the name never stands for a file whose content
        // a power cut can still take away.
        self.file.sync_all()?;
        fs::rename(&self.partial, &self.path)
        // Dropping `self` now finds no file of the partial name, or removes the one that could
        // not be renamed.
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        // After a rename there is nothing to remove, and whether there was changes nothing for
        // the caller.
        let _ = fs::remove_file(&self.partial);
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "a failed test may panic")]

    use core::time::Duration;

    use super::*;
    use crate::mp4::Sample;

    /// A directory for the files of one test, removed when the value is dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        /// Creates a directory that no other test and no other run of the tests uses.
        fn new(test: &str) -> Self {
            let name = format!("replaytrace-test-{}-{test}", std::process::id());
            let directory = env::temp_dir().join(name);
            fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }

        /// Returns the names of the files in the directory.
        fn files(&self) -> Vec<OsString> {
            let mut names: Vec<OsString> = fs::read_dir(&self.0)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Returns a track of one sample of `data`, which is valid only if `data` is three bytes.
    fn track<'a>(data: &'a [&'a [u8]], samples: &'a [Sample]) -> Track<'a> {
        Track {
            sps: &[0x67, 100, 0, 51],
            pps: &[0x68, 0xEE],
            samples,
            data,
            end: Duration::from_millis(10),
        }
    }

    /// One sample of three bytes.
    const SAMPLES: [Sample; 1] = [Sample {
        timestamp: Duration::ZERO,
        size: 3,
        is_sync: true,
    }];

    #[test]
    #[cfg_attr(miri, ignore = "Miri keeps tests from the file system")]
    fn given_a_clip_when_finished_then_only_the_file_of_its_name_is_there() {
        let scratch = Scratch::new("finished");
        let path = scratch.0.join("clip.mp4");

        let pending = Pending::create(&path).unwrap();
        assert_eq!(scratch.files(), [".clip.mp4.part"]);
        pending.finish(&track(&[&[1, 2, 3]], &SAMPLES)).unwrap();

        assert_eq!(scratch.files(), ["clip.mp4"]);
        assert!(fs::read(&path).unwrap().ends_with(&[1, 2, 3]));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri keeps tests from the file system")]
    fn given_a_clip_that_cannot_be_written_when_finished_then_the_earlier_clip_is_as_it_was() {
        let scratch = Scratch::new("failed");
        let path = scratch.0.join("clip.mp4");
        fs::write(&path, b"an earlier clip").unwrap();

        // Two bytes of data where the sample says three, which the writer refuses.
        let pending = Pending::create(&path).unwrap();
        let result = pending.finish(&track(&[&[1, 2]], &SAMPLES));

        assert!(result.is_err());
        assert_eq!(scratch.files(), ["clip.mp4"]);
        assert_eq!(fs::read(&path).unwrap(), b"an earlier clip");
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri keeps tests from the file system")]
    fn given_a_directory_that_does_not_exist_when_a_clip_is_started_in_it_then_it_fails() {
        let scratch = Scratch::new("missing");

        let result = Pending::create(&scratch.0.join("missing").join("clip.mp4"));

        assert!(result.is_err());
        assert!(scratch.files().is_empty());
    }

    #[test]
    fn given_a_time_when_a_clip_is_named_then_the_name_sorts_by_date_and_has_no_colon() {
        let time = LocalTime {
            year: 2026,
            month: 3,
            day: 7,
            hour: 9,
            minute: 5,
            second: 0,
        };

        assert_eq!(file_name(time), "2026-03-07 09.05.00.mp4");
    }
}
