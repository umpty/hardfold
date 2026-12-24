//! Measures the budgets of `docs/brief.md` and fails when one is exceeded.
//!
//! Uses a tree of 100,000 files in `target/budgets`, which is made on the first
//! run. When fclones is installed it examines the same tree.
#![forbid(unsafe_code)]

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const BINARY: &str = env!("CARGO_BIN_EXE_hardfold");
const FILES: u64 = 100_000;
const DIRECTORIES: u64 = 1_000;
const STARTS: usize = 200;
const ROUNDS: usize = 5;
const MAX_START: Duration = Duration::from_millis(50);
/// How much longer than fclones it may take.
const SLOWER: f64 = if cfg!(target_os = "macos") { 1.25 } else { 1.0 };
const MAX_RESIDENT_MIB: u64 = 150;

fn main() -> ExitCode {
    match measure() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) | Err(_) => ExitCode::FAILURE,
    }
}

/// Returns whether every budget is met.
fn measure() -> io::Result<bool> {
    let mut out = io::stdout().lock();
    let tree = tree();
    let mut starts: Vec<Duration> = (0..STARTS).map(|_| time(BINARY, &["--version"])).collect();
    starts.sort();
    let start = starts[STARTS * 99 / 100];
    writeln!(
        out,
        "start, 99th percentile: {start:?}, maximum: {:?}",
        starts[STARTS - 1]
    )?;

    let tree = tree.to_str().unwrap_or_default();
    let find = fastest(BINARY, &["find", "--quiet", tree]);
    writeln!(out, "find on {FILES} files, best of {ROUNDS}: {find:?}")?;
    let is_slower = Command::new("fclones")
        .arg("--version")
        .stdout(Stdio::null())
        .status()
        .is_ok()
        && {
            let other = fastest("fclones", &["group", tree]);
            writeln!(out, "fclones on the same files: {other:?}")?;
            find.as_secs_f64() > other.as_secs_f64() * SLOWER
        };
    let resident = resident_mib(&["find", "--quiet", tree]);
    writeln!(out, "resident memory of find: {resident:?} MiB")?;

    let is_within =
        start < MAX_START && !is_slower && resident.is_some_and(|mib| mib < MAX_RESIDENT_MIB);
    writeln!(
        out,
        "{}",
        if is_within {
            "within budget"
        } else {
            "OVER BUDGET"
        }
    )?;
    Ok(is_within)
}

fn time(program: &str, arguments: &[&str]) -> Duration {
    let start = Instant::now();
    let status = Command::new(program)
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("the program starts");
    assert!(status.success(), "{program} {arguments:?}");
    start.elapsed()
}

fn fastest(program: &str, arguments: &[&str]) -> Duration {
    let times = (0..ROUNDS).map(|_| time(program, arguments));
    times.min().unwrap_or_default()
}

/// Asks the `time` of the system, which reports bytes on macOS and KiB on Linux.
fn resident_mib(arguments: &[&str]) -> Option<u64> {
    let (option, label, unit) = if cfg!(target_os = "macos") {
        ("-l", "maximum resident set size", 1024 * 1024)
    } else {
        ("-v", "Maximum resident set size", 1024)
    };
    let output = Command::new("/usr/bin/time")
        .arg(option)
        .arg(BINARY)
        .args(arguments)
        .output()
        .ok()?;
    let report = String::from_utf8(output.stderr).ok()?;
    let line = report.lines().find(|line| line.contains(label))?;
    let number = line
        .split_whitespace()
        .find_map(|word| word.parse::<u64>().ok())?;
    Some(number / unit)
}

/// Every third file is a copy. Sizes run from 200 bytes to 200 KB, small ones
/// being the most common.
fn tree() -> PathBuf {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/budgets");
    if tree.join("complete").exists() {
        return tree;
    }
    for directory in 0..DIRECTORIES {
        let path = tree.join(directory.to_string());
        fs::create_dir_all(&path).expect("the tree can be made");
        for file in (directory..FILES).step_by(usize::try_from(DIRECTORIES).unwrap_or(usize::MAX)) {
            let content = if file % 3 == 0 { file / 6 } else { file };
            let length = 200 << (content % 101 / 10);
            let text = format!("{content:016}\n").repeat(length / 17 + 1);
            fs::write(path.join(format!("{file}.txt")), text).expect("the tree can be made");
        }
    }
    fs::write(tree.join("complete"), "").expect("the tree can be made");
    tree
}
