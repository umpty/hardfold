use std::fs::{self, Permissions};
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

use crate::common::{Tree, is_root};

/// The name that a process that has ended would have given a temporary link.
fn name_of_a_dead_run() -> String {
    let mut child = Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    format!(".hardfold-{}-0", child.id())
}

/// Every name with its content.
fn contents(tree: &Tree) -> Vec<(String, String)> {
    let mut contents: Vec<_> = fs::read_dir(tree.path("."))
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            (name, fs::read_to_string(entry.path()).unwrap())
        })
        .collect();
    contents.sort();
    contents
}

#[test]
fn removes_the_replaced_file_of_a_run_that_was_killed() {
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("a", "text"), (&name, "text")]);
    fs::hard_link(tree.path("a"), tree.path("b")).unwrap();
    let dry = tree.run(&["link", "--dry-run", "."]);
    assert_eq!(
        dry.stdout,
        format!("would remove ./{name} with the content of ./a\n")
    );
    assert_eq!(
        dry.stderr,
        "hardfold: 0 files can be linked and 1 temporary link removed, which frees 4 B\n"
    );
    let json = tree.run(&["link", "--yes", "--json", "."]);
    assert_eq!(
        json.stdout,
        format!(
            "{{\"action\":\"removed\",\"path\":\"./{name}\",\"target\":\"./a\",\"freed\":4}}\n"
        )
    );
    assert_eq!(
        json.stderr,
        "hardfold: linked 0 files, removed 1 temporary link, freed 4 B\n"
    );
    assert_eq!(json.code, Some(0));
    assert_eq!(
        contents(&tree),
        [("a".into(), "text".into()), ("b".into(), "text".into())]
    );
}

#[test]
fn removes_the_new_name_of_a_run_that_was_killed_and_links_the_rest() {
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("in/a", "text"), ("in/deep/b", "text")]);
    let leftover = tree.path("in/deep").join(&name);
    fs::hard_link(tree.path("in/a"), &leftover).unwrap();
    let dry = tree.run(&["link", "--dry-run", "in"]);
    assert_eq!(
        dry.stderr,
        "hardfold: 1 file can be linked and 1 temporary link removed, which frees 4 B\n"
    );
    let run = tree.run(&["link", "--yes", "in"]);
    assert_eq!(
        run.stdout,
        format!("linked in/deep/b to in/a\nremoved in/deep/{name} with the content of in/a\n")
    );
    assert_eq!(
        run.stderr,
        "hardfold: linked 1 file, removed 1 temporary link, freed 4 B\n"
    );
    assert!(!leftover.exists());
    assert_eq!(tree.inode("in/a"), tree.inode("in/deep/b"));
}

#[test]
fn keeps_a_leftover_that_may_be_the_only_copy() {
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("a", "text"), (&name, "TEXT")]);
    let run = tree.run(&["link", "--yes", "--quiet", "."]);
    assert_eq!(run.stdout, "");
    assert_eq!(
        run.stderr,
        format!(
            "hardfold: ./{name} was left behind by a run that was killed, and no other file is \
             known to have its content. Look at it before removing it\n"
        )
    );
    assert_eq!(run.code, Some(1));
    assert_eq!(fs::read_to_string(tree.path(&name)).unwrap(), "TEXT");
}

#[test]
fn keeps_a_leftover_with_other_permissions() {
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("a", "text"), (&name, "text")]);
    fs::set_permissions(tree.path(&name), Permissions::from_mode(0o600)).unwrap();
    assert_eq!(tree.run(&["link", "--yes", "."]).code, Some(1));
    assert!(tree.path(&name).exists());
}

#[test]
fn leaves_the_links_of_a_running_process_alone() {
    let name = format!(".hardfold-{}-0", std::process::id());
    let tree = Tree::new(&[("a", "text"), (&name, "text")]);
    let run = tree.run(&["link", "--yes", "."]);
    assert_eq!(run.stdout, "");
    assert!(
        run.stderr
            .contains("a temporary link of a run that is not finished"),
        "{}",
        run.stderr
    );
    assert_eq!(run.code, Some(0));
    assert!(tree.path(&name).exists());
}

#[test]
fn find_changes_nothing_and_says_what_removes_a_leftover() {
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("a", "text"), (&name, "text")]);
    let run = tree.run(&["find", "."]);
    assert_eq!(run.stdout, "");
    assert!(
        run.stderr.contains(&format!(
            "skipped ./{name}: left behind by a run that was killed. hardfold link removes it"
        )),
        "{}",
        run.stderr
    );
    assert!(tree.path(&name).exists());
}

#[test]
fn a_leftover_in_a_closed_directory_is_reported() {
    if is_root() {
        return;
    }
    let name = name_of_a_dead_run();
    let tree = Tree::new(&[("in/a", "text"), (&format!("in/{name}"), "text")]);
    fs::set_permissions(tree.path("in"), Permissions::from_mode(0o500)).unwrap();
    let run = tree.run(&["link", "--yes", "--quiet", "in"]);
    fs::set_permissions(tree.path("in"), Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        run.stderr,
        format!("hardfold: cannot remove in/{name}: Permission denied (os error 13)\n")
    );
    assert_eq!(run.code, Some(1));
}

/// Kills runs while they link. Every name has to keep its content all the time,
/// and a run that ends has to clean up after all of them.
#[test]
fn nothing_is_lost_or_left_when_runs_are_killed() {
    const ROUNDS: usize = 20;
    let expected: Vec<(String, String)> = (0..400)
        .map(|number| (format!("{number:03}"), format!("{:03}", number / 10)))
        .collect();
    let files: Vec<(&str, &str)> = expected
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let mut left_behind = 0;
    for round in 0..ROUNDS {
        let tree = Tree::new(&files);
        let mut child = tree
            .command(&["link", "--yes", "--quiet", "."])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        stdout.read_exact(&mut vec![0; 1 + round * 200]).unwrap();
        child.kill().unwrap();
        child.wait().unwrap();

        let (left, kept): (Vec<_>, Vec<_>) = contents(&tree)
            .into_iter()
            .partition(|(name, _)| name.starts_with(".hardfold-"));
        assert_eq!(kept, expected);
        left_behind += left.len();

        let run = tree.run(&["link", "--yes", "--quiet", "."]);
        assert_eq!((run.stderr.as_str(), run.code), ("", Some(0)));
        assert_eq!(contents(&tree), expected);
        assert_eq!(tree.inode("000"), tree.inode("009"));
    }
    assert!(left_behind > 0, "every run was killed between two files");
}
