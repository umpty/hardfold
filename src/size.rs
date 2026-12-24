//! Sizes and numbers, as written by and for people.

const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
const STEP: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("use a whole number of bytes, or a number followed by K, M, G or T")]
pub struct InvalidSize;

/// Reads a size such as `4096`, `64K` or `2G`. Units are powers of 1024.
pub fn parse(text: &str) -> Result<u64, InvalidSize> {
    let digits = text.trim_end_matches(|character: char| !character.is_ascii_digit());
    let exponent = match text[digits.len()..].to_ascii_uppercase().as_str() {
        "" | "B" => 0,
        "K" | "KIB" => 1,
        "M" | "MIB" => 2,
        "G" | "GIB" => 3,
        "T" | "TIB" => 4,
        _ => return Err(InvalidSize),
    };
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(InvalidSize);
    }
    let number: u64 = digits.parse().map_err(|_| InvalidSize)?;
    number.checked_mul(STEP.pow(exponent)).ok_or(InvalidSize)
}

/// Writes a size with one decimal in the largest unit that fits, rounded down.
pub fn format(bytes: u64) -> String {
    let mut unit = 0;
    let mut divisor = 1;
    while bytes / divisor >= STEP && unit + 1 < UNITS.len() {
        divisor *= STEP;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let whole = bytes / divisor;
    let tenth = (bytes % divisor) * 10 / divisor;
    format!("{whole}.{tenth} {}", UNITS[unit])
}

/// Writes a number with its noun, in the plural where it needs one.
pub fn count(number: u64, noun: &str) -> String {
    let ending = if number == 1 { "" } else { "s" };
    format!("{number} {noun}{ending}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_units() {
        assert_eq!(parse("0"), Ok(0));
        assert_eq!(parse("4096"), Ok(4096));
        assert_eq!(parse("64K"), Ok(65536));
        assert_eq!(parse("1kib"), Ok(1024));
        assert_eq!(parse("2G"), Ok(2 << 30));
        assert_eq!(parse("1T"), Ok(1 << 40));
    }

    #[test]
    fn rejects_what_is_not_a_size() {
        for text in [
            "",
            "K",
            "-1",
            "+1",
            "1.5M",
            "1X",
            "1 0",
            "20000000T",
            "99999999999999999999",
        ] {
            assert_eq!(parse(text), Err(InvalidSize), "{text}");
        }
    }

    #[test]
    fn formats_with_one_decimal() {
        assert_eq!(format(0), "0 B");
        assert_eq!(format(1023), "1023 B");
        assert_eq!(format(1536), "1.5 KiB");
        assert_eq!(format(1024 * 1024 - 1), "1023.9 KiB");
        assert_eq!(format(u64::MAX), "16777215.9 TiB");
    }

    #[test]
    fn counts_in_the_plural() {
        assert_eq!(count(0, "file"), "0 files");
        assert_eq!(count(1, "file"), "1 file");
    }
}
