use std::fs::{self, Permissions};
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::process::Stdio;

use crate::common::{Tree, is_root};

#[test]
fn lists_equal_files_with_the_most_space_first() {
    let tree = Tree::new(&[
        ("a/one", "small"),
        ("b/one", "small"),
        ("a/two", "a longer text"),
        ("b/two", "a longer text"),
        ("only", "something"),
        ("same-size", "SMALL"),
    ]);
    let run = tree.run(&["find", "."]);
    assert_eq!(
        run.stdout,
        "2 files of 13 B, 13 B reclaimable\n  ./a/two\n  ./b/two\n\n\
         2 files of 5 B, 5 B reclaimable\n  ./a/one\n  ./b/one\n\n"
    );
    assert_eq!(
        run.stderr,
        "hardfold: 2 groups of equal files, 18 B reclaimable\n"
    );
    assert_eq!(run.code, Some(0));
}

#[test]
fn compares_beyond_the_prefix() {
    let long = "x".repeat(300_000);
    let tree = Tree::new(&[("a", &long), ("b", &long)]);
    tree.write("c", format!("{}y", &long[1..]).as_bytes());
    let run = tree.run(&["find", "--quiet", "."]);
    assert_eq!(
        run.stdout,
        "2 files of 292.9 KiB, 292.9 KiB reclaimable\n  ./a\n  ./b\n\n"
    );
    assert_eq!(run.stderr, "");
}

#[test]
fn says_nothing_on_stdout_without_duplicates() {
    let tree = Tree::new(&[("a", "1"), ("b", "2"), ("empty", ""), ("empty too", "")]);
    let run = tree.run(&["find", "."]);
    assert_eq!(run.stdout, "");
    assert_eq!(run.code, Some(0));
}

#[test]
fn counts_no_space_for_existing_hard_links() {
    let tree = Tree::new(&[("a", "text"), ("copy", "text"), ("alone", "other")]);
    fs::hard_link(tree.path("a"), tree.path("b")).unwrap();
    fs::hard_link(tree.path("alone"), tree.path("alone too")).unwrap();
    let run = tree.run(&["find", "--quiet", "a", "b", "copy", "alone", "alone too"]);
    assert_eq!(
        run.stdout,
        "2 files of 4 B, 4 B reclaimable\n  a\n  b (hard link to the line above)\n  copy\n\n"
    );
}

#[test]
fn counts_no_space_for_a_copy_with_a_name_elsewhere() {
    let tree = Tree::new(&[("in/a", "text"), ("in/b", "text")]);
    for name in ["a", "b"] {
        fs::hard_link(tree.path("in").join(name), tree.path(format!("out-{name}"))).unwrap();
    }
    let run = tree.run(&["find", "--quiet", "in"]);
    assert_eq!(
        run.stdout,
        "2 files of 4 B, 0 B reclaimable\n  in/a\n  in/b\n\n"
    );
}

#[test]
fn examines_a_file_once_when_paths_overlap() {
    let tree = Tree::new(&[("a/x", "text"), ("a/b/y", "text")]);
    tree.age("a/x", 1000);
    symlink("a", tree.path("link")).unwrap();
    let run = tree.run(&[
        "find",
        "--quiet",
        "a",
        "a/",
        "./a/b",
        "link",
        "a/x",
        "a/b/../b/y",
    ]);
    assert_eq!(
        run.stdout,
        "2 files of 4 B, 4 B reclaimable\n  a/x\n  ./a/b/y\n\n"
    );
    let files = tree.run(&["find", "--quiet", "a/x", "./a/x"]);
    assert_eq!(files.stdout, "");
}

#[test]
fn does_not_follow_symbolic_links_inside_a_tree() {
    let tree = Tree::new(&[("in/a", "text"), ("out/b", "text")]);
    symlink("a", tree.path("in/file")).unwrap();
    symlink("../out", tree.path("in/directory")).unwrap();
    symlink("..", tree.path("in/loop")).unwrap();
    symlink("nowhere", tree.path("in/broken")).unwrap();
    let run = tree.run(&["find", "--quiet", "in"]);
    assert_eq!((run.stdout.as_str(), run.stderr.as_str()), ("", ""));
}

#[test]
fn never_opens_a_named_pipe() {
    let tree = Tree::new(&[("a", "text")]);
    let made = std::process::Command::new("mkfifo")
        .arg(tree.path("pipe"))
        .status()
        .unwrap();
    assert!(made.success());
    assert_eq!(tree.run(&["find", "--quiet", "."]).code, Some(0));
    let named = tree.run(&["find", "pipe"]);
    assert_eq!(
        named.stderr,
        "hardfold: cannot read pipe: not a regular file or directory\n"
    );
    assert_eq!(named.code, Some(1));
}

#[test]
fn reports_what_it_cannot_read_and_goes_on() {
    if is_root() {
        return;
    }
    let tree = Tree::new(&[
        ("a", "text"),
        ("b", "text"),
        ("c", "text"),
        ("closed/d", "text"),
    ]);
    fs::set_permissions(tree.path("c"), Permissions::from_mode(0o000)).unwrap();
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o000)).unwrap();
    let run = tree.run(&["find", "--quiet", "."]);
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        run.stdout,
        "2 files of 4 B, 4 B reclaimable\n  ./a\n  ./b\n\n"
    );
    assert_eq!(
        run.stderr,
        "hardfold: cannot read ./closed: Permission denied (os error 13)\n\
         hardfold: cannot read ./c: Permission denied (os error 13)\n"
    );
    assert_eq!(run.code, Some(1));
}

#[test]
fn refuses_a_missing_path_before_doing_anything() {
    let tree = Tree::new(&[("a", "text"), ("b", "text")]);
    let run = tree.run(&["find", ".", "missing"]);
    assert_eq!(run.stdout, "");
    assert_eq!(
        run.stderr,
        "hardfold: cannot read missing: No such file or directory (os error 2)\n"
    );
    assert_eq!(run.code, Some(1));
}

#[test]
fn filters_by_size_and_name() {
    let tree = Tree::new(&[
        ("a", "12345"),
        ("b", "12345"),
        ("c", "1234"),
        ("d", "1234"),
        (".git/x", "12345"),
        ("deep/y.tmp", "12345"),
    ]);
    let run = tree.run(&[
        "find",
        "--quiet",
        "--min-size=5",
        "--exclude",
        ".git",
        "--exclude=*.tmp",
        ".",
    ]);
    assert_eq!(
        run.stdout,
        "2 files of 5 B, 5 B reclaimable\n  ./a\n  ./b\n\n"
    );
}

#[test]
fn escapes_names_in_text_and_keeps_them_in_json() {
    let tree = Tree::new(&[("a\nb", "text"), ("a\u{1b}[2J", "text")]);
    let text = tree.run(&["find", "--quiet", "."]);
    assert_eq!(
        text.stdout,
        "2 files of 4 B, 4 B reclaimable\n  ./a\\nb\n  ./a\\u{1b}[2J\n\n"
    );
    let json = tree.run(&["find", "--quiet", "--json", "."]);
    let group: serde_json::Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(group["files"][0]["path"], "./a\nb");
    assert_eq!(json.stdout.lines().count(), 1);
}

#[test]
fn json_has_the_documented_fields() {
    let tree = Tree::new(&[("a", "text"), ("b", "text")]);
    let run = tree.run(&["find", "--json", "."]);
    let group: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
    let device = &group["files"][0]["device"];
    assert_eq!(
        group,
        serde_json::json!({
            "size": 4,
            "reclaimable": 4,
            "files": [
                {"path": "./a", "device": device, "inode": tree.inode("a")},
                {"path": "./b", "device": device, "inode": tree.inode("b")},
            ],
        })
    );
}

#[cfg(target_os = "linux")]
#[test]
fn json_keeps_the_bytes_of_a_name_that_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tree = Tree::new(&[("a", "text")]);
    tree.write(OsStr::from_bytes(b"b\xff"), b"text");
    let run = tree.run(&["find", "--json", "."]);
    let group: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(group["files"][1]["path"], "./b\u{fffd}");
    assert_eq!(group["files"][1]["path_hex"], "2e2f62ff");
}

#[test]
fn stops_quietly_when_the_reader_goes_away() {
    let files: Vec<(String, String)> = (0..4000)
        .map(|n| (format!("{n}"), format!("{}", n / 2)))
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let tree = Tree::new(&files);
    let mut child = tree
        .command(&["find", "--quiet", "."])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 10];
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut first).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn explains_wrong_usage() {
    let tree = Tree::new(&[]);
    for (arguments, message) in [
        (&["find"][..], "<PATH>..."),
        (&["finds"], "'find'"),
        (&["find", ".", "--min-sze=1"], "'--min-size'"),
        (&["find", ".", "--min-size=big"], "whole number of bytes"),
        (&["find", "-"], "./-"),
        (&["find", ""], "cannot be empty"),
        (&["find", ".", "--exclude=.git/"], "without a /"),
        (&["find", ".", "--qui"], "--quiet"),
    ] {
        let run = tree.run(arguments);
        assert_eq!(run.code, Some(2), "{arguments:?}");
        assert_eq!(run.stdout, "");
        assert!(
            run.stderr.contains(message),
            "{arguments:?}: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("Usage: hardfold"),
            "{arguments:?}: {}",
            run.stderr
        );
    }
}
