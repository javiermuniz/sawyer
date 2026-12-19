//! The file with the full output of a script.
//!
//! The model gets the head of an output that is above the output limits.
//! The `exec` tool then writes the full output to a file, and the result
//! gives the path. The model can read the file with its file tools.
//!
//! Where the file is: one directory for each user, which the caller gives
//! in [`Options::output_dir`]. The CLI uses a subdirectory of its config
//! directory. The path does not depend on the session or on the working
//! directory, so a resumed session finds the file at the same path.
//!
//! How long the file stays: [`KEEP_DAYS`] days. [`prune_output_files`] then
//! replaces its contents with a short text that says that the output is
//! gone. Thus a read of the path in a resumed session gives a clear answer.
//! The short text stays for [`KEEP_NOTICE_DAYS`] days, and then the file is
//! removed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::engine::Limits;

/// The number of days that a full output file stays.
pub const KEEP_DAYS: u64 = 30;

/// The number of days that the text of a removed output stays at its path.
pub const KEEP_NOTICE_DAYS: u64 = 365;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The contents of a file after its output was removed.
const GONE: &str = include_str!("../prompts/exec-output-gone.md");

/// The configuration of an `exec` tool.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub limits: Limits,
    /// The directory for the full output files. `None`: the tool writes no
    /// file, and an output above the limits loses its tail.
    pub output_dir: Option<PathBuf>,
}

/// Write `text` to a new file in `dir`. `call` is the id of the `exec`
/// call. It is a part of the file name, so a person can find the file of a
/// call.
///
/// Only the user can read the file, on a system with file modes.
pub(crate) fn save(dir: &Path, call: &str, text: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    restrict(dir, 0o700);
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let call: String = call
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => c,
            _ => '_',
        })
        .take(80)
        .collect();
    // Two calls can have the same id in the same second, for example in two
    // sessions. A number makes the name free.
    for number in 0..100 {
        let name = match number {
            0 => format!("{seconds}-{call}.txt"),
            number => format!("{seconds}-{call}-{number}.txt"),
        };
        let path = dir.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free file name",
    ))
}

/// Let only the user use `path`, on a system with file modes.
fn restrict(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// Remove the old outputs in `dir`. A caller does this one time when its
/// process starts.
///
/// - A file that is older than [`KEEP_DAYS`] days gets the text that says
///   that the output is gone.
/// - A file with that text that is older than [`KEEP_NOTICE_DAYS`] days is
///   removed.
///
/// A failure changes nothing: the file stays for the next start.
pub fn prune_output_files(dir: &Path) {
    prune_at(dir, SystemTime::now());
}

fn prune_at(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // The data of the directory entry can be old on Windows, so read the
        // data of the file. A link is not a file here, so it stays.
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || path.extension().is_none_or(|ext| ext != "txt") {
            continue;
        }
        let Some(age) = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
        else {
            continue;
        };
        if age <= DAY * KEEP_DAYS as u32 {
            continue;
        }
        // The write of the text gave the file a new time, so the age of a
        // file with the text is the age of the text.
        let gone = meta.len() == GONE.len() as u64
            && std::fs::read(&path).is_ok_and(|bytes| bytes == GONE.as_bytes());
        if !gone {
            let _ = std::fs::write(&path, GONE);
        } else if age > DAY * KEEP_NOTICE_DAYS as u32 {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// The last day on which a file that was written now is sure to have its
/// output, as `YYYY-MM-DD` in UTC.
pub(crate) fn kept_until() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    date_of(last_sure_day(seconds))
}

/// The last day, as a number of days after 1970-01-01, in which a file that
/// was written at the time `written` is sure to have its output. `written`
/// is in seconds after 1970-01-01.
///
/// A file from day `d` stays until the same time of day `d + KEEP_DAYS`.
/// Thus it can be gone during that day, and the day before is the last one
/// in which it stays for the full day.
fn last_sure_day(written: u64) -> u64 {
    written / DAY.as_secs() + KEEP_DAYS - 1
}

/// The date of the day `days` after 1970-01-01, as `YYYY-MM-DD`.
fn date_of(days: u64) -> String {
    let days = i64::try_from(days).unwrap_or(0);
    let (year, month, day) = sawyer_agent::session::civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_output_is_a_new_file_with_the_text_and_the_call_id() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let dir = dir.path().join("exec-output");
        let first = save(&dir, "toolu_01/Ab.C", "the full output").expect("a file");
        assert_eq!(
            std::fs::read_to_string(&first).expect("the file"),
            "the full output"
        );
        let name = first.file_name().expect("a name").to_string_lossy();
        assert!(name.ends_with("-toolu_01_Ab_C.txt"), "{name}");
        assert_eq!(first.parent(), Some(dir.as_path()));

        // A second output of the same call is a second file.
        let second = save(&dir, "toolu_01/Ab.C", "more").expect("a file");
        assert_ne!(first, second);
        assert_eq!(
            std::fs::read_to_string(&first).expect("the file"),
            "the full output"
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_a_saved_output() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("a temporary directory");
        let dir = dir.path().join("exec-output");
        let file = save(&dir, "call", "text").expect("a file");
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn an_old_output_becomes_the_text_that_it_is_gone_and_then_the_file_goes() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let file = save(dir.path(), "call", "the full output").expect("a file");
        let other = dir.path().join("notes.md");
        std::fs::write(&other, "not an output file").expect("a file");
        let read = || std::fs::read_to_string(&file).expect("the file");
        let now = SystemTime::now();
        let after = |days: u64| now + DAY * days as u32;

        // The file stays for the full time.
        prune_at(dir.path(), after(KEEP_DAYS - 1));
        assert_eq!(read(), "the full output");

        // Then the text says that the output is gone.
        prune_at(dir.path(), after(KEEP_DAYS + 1));
        assert_eq!(read(), GONE);
        assert!(GONE.contains("is gone"), "{GONE}");
        assert!(GONE.contains(&format!("for {KEEP_DAYS} days")), "{GONE}");

        // The text stays: its age starts at its write.
        prune_at(dir.path(), after(KEEP_NOTICE_DAYS - 1));
        assert_eq!(read(), GONE);

        prune_at(dir.path(), after(KEEP_NOTICE_DAYS + 2));
        assert!(!file.exists());
        // A file that is not an output file stays.
        assert!(other.exists());

        // A directory that does not exist is not an error.
        prune_at(&dir.path().join("absent"), now);
    }

    #[test]
    fn the_notice_names_the_last_day_in_which_the_output_is_sure_to_stay() {
        let day = DAY.as_secs();
        let keep = KEEP_DAYS * day;
        // A file from the first second and from the last second of a day.
        for written in [20_801 * day, 20_802 * day - 1] {
            let last = last_sure_day(written);
            assert_eq!(last, 20_801 + KEEP_DAYS - 1);
            // At the end of that day, the file is not older than the time
            // that it stays.
            let end_of_last = (last + 1) * day - 1;
            assert!(end_of_last - written <= keep);
        }
        // In the next day, a file from the first second of a day can be
        // gone.
        let written = 20_801 * day;
        let in_next = (last_sure_day(written) + 1) * day + 1;
        assert!(in_next - written > keep);
    }

    #[test]
    fn the_date_of_a_day_number_has_the_form_of_the_notice() {
        assert_eq!(date_of(0), "1970-01-01");
        assert_eq!(date_of(20_801), "2026-12-14");
    }
}
