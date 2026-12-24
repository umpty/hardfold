//! What can go wrong with one file, and what the user should know about.

use std::io;
use std::path::{Path, PathBuf};

/// Why one file or directory could not be examined or linked.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    #[error("cannot read {}: {source}", escape(.path))]
    Read { path: PathBuf, source: io::Error },
    #[error("cannot link {}: {source}", escape(.path))]
    Link { path: PathBuf, source: io::Error },
    #[error("cannot remove {}: {source}", escape(.path))]
    Remove { path: PathBuf, source: io::Error },
    #[error("{} was left behind by a run that was killed, and {}", escape(.path), belongs(.replaced.as_deref()))]
    Unique {
        path: PathBuf,
        /// The file it was made for, when that is still there.
        replaced: Option<PathBuf>,
    },
    #[error("cannot link in {}: its file system cannot exchange two names in one step, so every file in it was left alone", escape(.directory))]
    NoExchange { directory: PathBuf },
    #[error("cannot link in {}: another program has locked it, so the rest of it was left alone", escape(.directory))]
    Locked { directory: PathBuf },
    #[error("{} changed while {} was being linked to it, and both were left alone. A change that was meant for the second is in the first", escape(.keep), escape(.path))]
    KeptChanged { path: PathBuf, keep: PathBuf },
    #[error("{} changed during the run and was left alone", escape(.path))]
    Changed { path: PathBuf },
    #[error("{} holds a file that was replaced and changed at that moment, or a temporary link. Look at it before removing it: {source}", escape(.path))]
    Leftover { path: PathBuf, source: io::Error },
}

fn belongs(replaced: Option<&Path>) -> String {
    match replaced {
        Some(path) => format!(
            "may hold a newer version of {}. Compare the two and keep the right one",
            escape(path)
        ),
        None => "the file it was made for is gone. Look at it before removing it".to_owned(),
    }
}

/// Something that was skipped on purpose.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Note {
    #[error("skipped {}: another file system. Name it as a path to include it", escape(.0))]
    OtherFileSystem(PathBuf),
    #[error("skipped {}: stored in the cloud and not on this disk", escape(.0))]
    NotOnDisk(PathBuf),
    #[error("skipped {}: a temporary link of a run that is not finished", escape(.0))]
    InUse(PathBuf),
    #[error("skipped {}: left behind by a run that was killed. hardfold link cleans it up", escape(.0))]
    Leftover(PathBuf),
    #[error("{} was not linked to {}: one of them has as many names as the file system allows", escape(.path), escape(.keep))]
    Full { path: PathBuf, keep: PathBuf },
}

/// Writes a path so that no name can break a line or control a terminal.
///
/// Control characters, characters that reorder text and bytes that are not
/// UTF-8 are written as escapes, and a backslash is doubled so that the result
/// is unambiguous.
pub fn escape(path: impl AsRef<Path>) -> String {
    use std::fmt::Write;
    use std::os::unix::ffi::OsStrExt;

    let mut text = String::new();
    for chunk in path.as_ref().as_os_str().as_bytes().utf8_chunks() {
        for character in chunk.valid().chars() {
            if character == '\\' || character.is_control() || reorders_text(character) {
                text.extend(character.escape_default());
            } else {
                text.push(character);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(text, "\\x{byte:02x}");
        }
    }
    text
}

fn reorders_text(character: char) -> bool {
    matches!(character, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn escapes_what_a_terminal_would_obey() {
        assert_eq!(escape("plain name é"), "plain name é");
        assert_eq!(escape("a\nb\u{1b}[31m"), "a\\nb\\u{1b}[31m");
        assert_eq!(escape("back\\slash"), "back\\\\slash");
        assert_eq!(escape("\u{202e}gpj.exe"), "\\u{202e}gpj.exe");
        assert_eq!(escape(OsStr::from_bytes(b"a\xffb")), "a\\xffb");
    }
}
