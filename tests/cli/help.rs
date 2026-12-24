use crate::common::Tree;

#[test]
fn prints_the_version() {
    let run = Tree::new(&[]).run(&["--version"]);
    assert_eq!(
        run.stdout,
        format!("hardfold {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(run.code, Some(0));
}

#[test]
fn help_describes_every_option() {
    let tree = Tree::new(&[]);
    for (name, arguments) in [
        ("program", &["--help"][..]),
        ("find", &["find", "--help"]),
        ("link", &["link", "--help"]),
    ] {
        let mut command = tree.command(arguments);
        let output = command.env("COLUMNS", "80").output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        insta::assert_snapshot!(name, String::from_utf8(output.stdout).unwrap());
    }
}

#[test]
fn prints_completions_and_manual_pages() {
    let tree = Tree::new(&[]);
    for (arguments, expected) in [
        (&["completions", "bash"][..], "--same-time"),
        (&["completions", "zsh"], "--same-time"),
        (&["completions", "fish"], "same-time"),
        (&["man"], "hardfold"),
        (&["man", "find"], "min\\-size"),
        (&["man", "link"], "same\\-time"),
    ] {
        let run = tree.run(arguments);
        assert_eq!((run.code, run.stderr.as_str()), (Some(0), ""));
        assert!(
            run.stdout.contains(expected),
            "{arguments:?}: {}",
            run.stdout
        );
    }
}
