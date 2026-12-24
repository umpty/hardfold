use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::Stdio;

use crate::common::{Tree, is_root};
use rustix::process::{Pid, Signal, kill_process};

/// `new` and `old` are equal, and `old` was modified first.
fn pair() -> Tree {
    let tree = Tree::new(&[("new", "text"), ("old", "text"), ("other", "none")]);
    tree.age("old", 1000);
    tree
}

fn names(tree: &Tree) -> Vec<String> {
    let entries = fs::read_dir(tree.path(".")).unwrap();
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn replaces_duplicates_by_links_to_the_oldest() {
    let tree = pair();
    let kept = tree.inode("old");
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(run.stdout, "linked ./new to ./old\n");
    assert_eq!(run.stderr, "hardfold: linked 1 file, freed 4 B\n");
    assert_eq!(run.code, Some(0));
    assert_eq!((tree.inode("new"), tree.inode("old")), (kept, kept));
    assert_eq!(fs::read_to_string(tree.path("new")).unwrap(), "text");
    assert_eq!(names(&tree), ["new", "old", "other"]);

    let again = tree.run(&["link", "--yes", "."]);
    assert_eq!(again.stdout, "");
    assert_eq!(
        again.stderr,
        "hardfold: 0 files can be linked, which frees 0 B\n"
    );
    assert_eq!(again.code, Some(0));
}

#[test]
fn dry_run_changes_nothing() {
    let tree = pair();
    let before = tree.inode("new");
    let run = tree.run(&["link", "--dry-run", "--yes", "."]);
    assert_eq!(run.stdout, "would link ./new to ./old\n");
    assert_eq!(
        run.stderr,
        "hardfold: 1 file can be linked, which frees 4 B\n"
    );
    assert_eq!(run.code, Some(0));
    assert_eq!(tree.inode("new"), before);
}

#[test]
fn needs_consent_when_there_is_nobody_to_ask() {
    let tree = pair();
    let before = tree.inode("new");
    let run = tree.run(&["link", "."]);
    assert!(
        run.stderr.contains("--yes") && run.stderr.contains("--dry-run"),
        "{}",
        run.stderr
    );
    assert_eq!(run.code, Some(2));
    assert_eq!(tree.inode("new"), before);
}

#[test]
fn json_has_the_documented_fields() {
    let tree = pair();
    tree.write("private", b"text");
    fs::set_permissions(tree.path("private"), Permissions::from_mode(0o600)).unwrap();
    let distinct =
        r#"{"action":"distinct","path":"./private","target":"./old","difference":"permissions"}"#;
    let dry = tree.run(&["link", "--dry-run", "--json", "."]);
    let would_link = r#"{"action":"would_link","path":"./new","target":"./old","freed":4}"#;
    assert_eq!(dry.stdout, format!("{distinct}\n{would_link}\n"));
    let run = tree.run(&["link", "--yes", "--json", "."]);
    let linked = r#"{"action":"linked","path":"./new","target":"./old","freed":4}"#;
    assert_eq!(run.stdout, format!("{distinct}\n{linked}\n"));
}

#[test]
fn replaces_every_name_and_counts_the_space_once() {
    let tree = pair();
    fs::hard_link(tree.path("new"), tree.path("newer")).unwrap();
    let run = tree.run(&["link", "--yes", "--json", "."]);
    let freed: Vec<u64> = run
        .stdout
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["freed"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(freed, [0, 4]);
    assert_eq!(tree.inode("newer"), tree.inode("old"));
    assert_eq!(fs::metadata(tree.path("old")).unwrap().nlink(), 3);
}

#[test]
fn prefers_the_copy_with_names_elsewhere() {
    let tree = Tree::new(&[("in/a", "text"), ("in/b", "text"), ("other", "none")]);
    tree.age("in/a", 1000);
    fs::hard_link(tree.path("in/b"), tree.path("outside")).unwrap();
    let run = tree.run(&["link", "--yes", "in"]);
    assert_eq!(run.stdout, "linked in/a to in/b\n");
    assert_eq!(run.stderr, "hardfold: linked 1 file, freed 4 B\n");
}

#[test]
fn leaves_files_with_other_permissions_alone() {
    let tree = pair();
    fs::set_permissions(tree.path("new"), Permissions::from_mode(0o600)).unwrap();
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(
        run.stdout,
        "left alone ./new with other permissions than ./old\n"
    );
    assert_eq!(run.code, Some(0));
    assert_ne!(tree.inode("new"), tree.inode("old"));
}

#[test]
fn links_within_each_set_of_equal_permissions() {
    let tree = Tree::new(&[("a", "text"), ("b", "text"), ("c", "text"), ("d", "text")]);
    for name in ["c", "d"] {
        fs::set_permissions(tree.path(name), Permissions::from_mode(0o600)).unwrap();
    }
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(run.stdout.matches("linked").count(), 2, "{}", run.stdout);
    assert_eq!(
        run.stdout.matches("left alone").count(),
        1,
        "{}",
        run.stdout
    );
    assert_eq!(tree.inode("a"), tree.inode("b"));
    assert_eq!(tree.inode("c"), tree.inode("d"));
}

#[test]
fn same_time_leaves_files_with_another_time_alone() {
    let tree = pair();
    let run = tree.run(&["link", "--yes", "--same-time", "."]);
    assert_eq!(
        run.stdout,
        "left alone ./new with other modification time than ./old\n"
    );
    assert_ne!(tree.inode("new"), tree.inode("old"));
}

/// Runs a command that prepares a file, and tells whether the system could.
#[cfg(target_os = "macos")]
fn prepare(tree: &Tree, command: &str, arguments: &[&str]) -> bool {
    let result = std::process::Command::new(command)
        .args(arguments)
        .current_dir(tree.path("."))
        .status();
    result.is_ok_and(|status| status.success())
}

#[cfg(target_os = "macos")]
#[test]
fn leaves_files_with_other_attributes_alone_on_macos() {
    for (command, arguments, difference) in [
        (
            "xattr",
            ["-w", "note", "text", "new"].as_slice(),
            "extended attributes",
        ),
        (
            "chmod",
            &["+a", "everyone deny delete", "new"],
            "access control list",
        ),
        ("chflags", &["hidden", "new"], "flags"),
    ] {
        let tree = pair();
        assert!(prepare(&tree, command, arguments));
        let run = tree.run(&["link", "--yes", "."]);
        assert_eq!(
            run.stdout,
            format!("left alone ./new with other {difference} than ./old\n")
        );
        assert_ne!(tree.inode("new"), tree.inode("old"));
        assert!(prepare(&tree, "chmod", &["-N", "new"]));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn links_files_with_equal_attributes_on_macos() {
    let tree = pair();
    for name in ["old", "new"] {
        assert!(prepare(
            &tree,
            "xattr",
            &["-w", "note", &"long".repeat(500), name]
        ));
        assert!(prepare(
            &tree,
            "chmod",
            &["+a", "everyone allow read", name]
        ));
    }
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(run.stdout, "linked ./new to ./old\n");
}

#[cfg(target_os = "linux")]
#[test]
fn leaves_files_with_other_attributes_alone_on_linux() {
    let tree = pair();
    let path = tree.path("new");
    rustix::fs::setxattr(&path, "user.note", b"text", rustix::fs::XattrFlags::empty()).unwrap();
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(
        run.stdout,
        "left alone ./new with other extended attributes than ./old\n"
    );
}

#[test]
fn reports_a_directory_it_cannot_write_to_and_goes_on() {
    if is_root() {
        return;
    }
    let tree = Tree::new(&[("a", "text"), ("b", "text"), ("closed/c", "text")]);
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o500)).unwrap();
    for (name, seconds) in [("a", 30), ("closed/c", 20), ("b", 10)] {
        tree.age(name, seconds);
    }
    let run = tree.run(&["link", "--yes", "--quiet", "."]);
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run.stdout, "linked ./b to ./a\n");
    assert_eq!(
        run.stderr,
        "hardfold: cannot link ./closed/c: Permission denied (os error 13)\n"
    );
    assert_eq!(run.code, Some(1));
}

#[test]
fn leaves_a_file_with_a_name_elsewhere_alone() {
    let tree = Tree::new(&[("in/x", "text"), ("in/y", "text")]);
    for name in ["x", "y"] {
        fs::hard_link(tree.path("in").join(name), tree.path(format!("out-{name}"))).unwrap();
    }
    tree.age("in/x", 1000);
    let run = tree.run(&["link", "--yes", "in"]);
    assert_eq!(
        run.stdout,
        "left alone in/y with a name outside the paths and the content of in/x\n"
    );
    assert_eq!(tree.inode("in/y"), tree.inode("out-y"));
    let json = tree.run(&["link", "--dry-run", "--json", "in"]);
    assert!(json.stdout.contains(r#""difference":"names elsewhere""#));
}

#[test]
fn dry_run_knows_a_directory_it_cannot_write_to() {
    if is_root() {
        return;
    }
    let tree = Tree::new(&[("a", "text"), ("closed/c", "text")]);
    tree.age("a", 30);
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o500)).unwrap();
    let runs = ["--dry-run", "--yes"].map(|option| tree.run(&["link", option, "."]));
    fs::set_permissions(tree.path("closed"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(runs[0], runs[1]);
    assert_eq!(runs[0].stdout, "");
    assert_eq!(runs[0].code, Some(1));
}

#[cfg(target_os = "macos")]
#[test]
fn leaves_immutable_files_alone() {
    let tree = pair();
    assert!(prepare(&tree, "chflags", &["uchg", "old", "new"]));
    let runs = ["--dry-run", "--yes"].map(|option| tree.run(&["link", option, "."]));
    assert!(prepare(&tree, "chflags", &["nouchg", "old", "new"]));
    assert_eq!(runs[0], runs[1]);
    assert_eq!(runs[0].stdout, "");
    assert_eq!(runs[0].code, Some(1));
}

#[test]
fn counts_only_space_that_is_used() {
    let tree = Tree::new(&[]);
    for name in ["a", "b"] {
        let file = File::create(tree.path(name)).unwrap();
        file.set_len(1 << 30).unwrap();
    }
    let run = tree.run(&["find", "--quiet", "--json", "."]);
    let group: serde_json::Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(group["size"], 1 << 30);
    assert!(group["reclaimable"].as_u64().unwrap() < 1 << 20);
}

#[test]
fn stops_when_the_output_is_closed() {
    let tree = pair();
    tree.write("private", b"text");
    fs::set_permissions(tree.path("private"), Permissions::from_mode(0o600)).unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = tree
        .command(&["link", "--yes", "--quiet", "."])
        .stdout(writer)
        .output()
        .unwrap();
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(
        message.contains("the output cannot be written"),
        "{message}"
    );
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn a_signal_stops_between_two_files() {
    for (signal, code) in [(Signal::INT, 130), (Signal::TERM, 143)] {
        let files: Vec<(String, String)> = (0..3000)
            .map(|number| (format!("{number:04}"), format!("{:04}", number / 3)))
            .collect();
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let tree = Tree::new(&files);
        let mut child = tree
            .command(&["link", "--yes", "--quiet", "--threads=2", "."])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_exact(&mut [0; 200]).unwrap();
        kill_process(Pid::from_child(&child), signal).unwrap();
        stdout.read_to_end(&mut Vec::new()).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(code));
        assert_eq!(
            names(&tree),
            files.iter().map(|(name, _)| *name).collect::<Vec<_>>()
        );
        for (name, text) in files {
            assert_eq!(fs::read_to_string(tree.path(name)).unwrap(), text);
        }
    }
}

/// Runs in a terminal, answers the question and returns what was shown.
fn answer(tree: &Tree, answer: &str) -> (String, Option<i32>) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let terminal = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    grantpt(&terminal).unwrap();
    unlockpt(&terminal).unwrap();
    let name = ptsname(&terminal, Vec::new())
        .unwrap()
        .into_string()
        .unwrap();
    let open = || File::options().read(true).write(true).open(&name).unwrap();
    let mut child = tree
        .command(&["link", "."])
        .stdin(open())
        .stderr(open())
        .stdout(Stdio::null())
        .env("TERM", "xterm")
        .spawn()
        .unwrap();
    let mut terminal = File::from(terminal);
    let mut shown = Vec::new();
    while !shown.ends_with(b"[y/N] ") {
        let mut byte = [0];
        terminal.read_exact(&mut byte).unwrap();
        shown.push(byte[0]);
    }
    terminal.write_all(answer.as_bytes()).unwrap();
    let code = child.wait().unwrap().code();
    (String::from_utf8(shown).unwrap(), code)
}

#[test]
fn asks_before_it_links_in_a_terminal() {
    let tree = pair();
    let before = tree.inode("new");
    let (shown, code) = answer(&tree, "\n");
    assert!(
        shown.ends_with("Replace 1 file by hard links and free 4 B? [y/N] "),
        "{shown}"
    );
    assert_eq!((code, tree.inode("new")), (Some(1), before));
    let (_, code) = answer(&tree, "y\n");
    assert_eq!((code, tree.inode("new")), (Some(0), tree.inode("old")));
}

#[test]
fn works_with_few_open_files() {
    let files: Vec<(String, &str)> = (0..300)
        .map(|n| (n.to_string(), if n % 2 == 0 { "even" } else { "odd" }))
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(name, text)| (name.as_str(), *text))
        .collect();
    for limit in ["ulimit -S -n 40", "ulimit -n 40"] {
        let tree = Tree::new(&files);
        let output = std::process::Command::new("sh")
            .args([
                "-c",
                &format!("{limit} && exec \"$0\" link --yes --threads 200 ."),
            ])
            .arg(crate::common::BINARY)
            .current_dir(tree.path("."))
            .output()
            .unwrap();
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(
            message.starts_with("hardfold: linked 298 files"),
            "{message}"
        );
    }
}
