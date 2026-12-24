//! Name patterns with `*` and `?`.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::str::FromStr;

/// Matches a whole file or directory name. `*` stands for any number of bytes
/// and `?` for one character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("use the name of a file or directory, without a /")]
pub struct InvalidPattern;

impl FromStr for Pattern {
    type Err = InvalidPattern;

    fn from_str(text: &str) -> Result<Self, InvalidPattern> {
        if text.is_empty() || text.contains('/') {
            return Err(InvalidPattern);
        }
        Ok(Self(text.to_owned()))
    }
}

impl Pattern {
    /// Tells whether `name` matches, in time proportional to the product of
    /// both lengths at worst.
    pub fn matches(&self, name: &OsStr) -> bool {
        let pattern = self.0.as_bytes();
        let name = name.as_bytes();
        let (mut at_pattern, mut at_name) = (0, 0);
        let mut retry = None;
        while at_name < name.len() {
            match pattern.get(at_pattern) {
                Some(b'*') => {
                    retry = Some((at_pattern + 1, at_name));
                    at_pattern += 1;
                }
                Some(b'?') => {
                    at_pattern += 1;
                    at_name += character_length(&name[at_name..]);
                }
                Some(byte) if *byte == name[at_name] => {
                    at_pattern += 1;
                    at_name += 1;
                }
                _ => {
                    let Some((after_star, start)) = retry else {
                        return false;
                    };
                    retry = Some((after_star, start + 1));
                    at_pattern = after_star;
                    at_name = start + 1;
                }
            }
        }
        pattern[at_pattern..].iter().all(|byte| *byte == b'*')
    }
}

fn character_length(bytes: &[u8]) -> usize {
    bytes
        .utf8_chunks()
        .next()
        .and_then(|chunk| chunk.valid().chars().next())
        .map_or(1, char::len_utf8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn matches(pattern: &str, name: &str) -> bool {
        Pattern(pattern.to_owned()).matches(OsStr::new(name))
    }

    #[test]
    fn matches_whole_names_only() {
        assert!(matches(".git", ".git"));
        assert!(!matches(".git", ".gitignore"));
        assert!(matches("*.tmp", "a.b.tmp"));
        assert!(matches("a*c*e", "abcde"));
        assert!(!matches("a*c*e", "abcd"));
        assert!(matches("*", "anything"));
        assert!(!matches("", "a"));
    }

    #[test]
    fn refuses_what_no_name_can_match() {
        for text in ["", ".git/", "a/b"] {
            assert_eq!(text.parse::<Pattern>(), Err(InvalidPattern), "{text}");
        }
    }

    #[test]
    fn question_mark_is_one_character() {
        assert!(matches("1?3", "1é3"));
        assert!(!matches("12?", "12"));
        assert!(!matches("12?", "1234"));
        let pattern: Pattern = "a?b".parse().unwrap();
        assert!(pattern.matches(OsStr::from_bytes(b"a\xffb")));
    }

    fn reference(pattern: &[u8], name: &[u8]) -> bool {
        match (pattern.first(), name.first()) {
            (None, None) => true,
            (Some(b'*'), _) => {
                reference(&pattern[1..], name)
                    || (!name.is_empty() && reference(pattern, &name[1..]))
            }
            (Some(b'?'), Some(_)) => reference(&pattern[1..], &name[1..]),
            (Some(a), Some(b)) if a == b => reference(&pattern[1..], &name[1..]),
            _ => false,
        }
    }

    proptest! {
        #[test]
        fn agrees_with_the_obvious_definition(pattern in "[ab*?]{0,8}", name in "[ab]{0,10}") {
            prop_assert_eq!(matches(&pattern, &name), reference(pattern.as_bytes(), name.as_bytes()));
        }
    }
}
