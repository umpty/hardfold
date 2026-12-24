#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

use hardfold::greet;

const NAME: &str = "hardfold";
const HELP: &str = "\
usage: hardfold [--help] [--version] [name]

exit codes: 0 done, 1 failed, 2 wrong usage
example: hardfold world
";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    ExitCode::from(run(&arguments, &mut io::stdout().lock(), &mut io::stderr()))
}

fn run(arguments: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let mut names = Vec::new();
    let mut options = true;
    for argument in arguments {
        match argument.as_str() {
            "--" if options => options = false,
            "--help" | "-h" if options => return finish(&write!(out, "{HELP}"), err),
            "--version" if options => {
                return finish(&writeln!(out, "{}", env!("CARGO_PKG_VERSION")), err);
            }
            option if options && option.starts_with('-') => return refuse(option, err),
            name => names.push(name),
        }
    }
    match names[..] {
        [] => finish(&writeln!(out, "{}", greet("world")), err),
        [name] => finish(&writeln!(out, "{}", greet(name)), err),
        [_, extra, ..] => refuse(extra, err),
    }
}

fn refuse(argument: &str, err: &mut impl Write) -> u8 {
    _ = write!(err, "{NAME}: unexpected argument {argument:?}\n{HELP}");
    2
}

fn finish(result: &io::Result<()>, err: &mut impl Write) -> u8 {
    match result {
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => {
            _ = writeln!(err, "{NAME}: {error}");
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(arguments: &[&str]) -> (u8, String, String) {
        let arguments: Vec<String> = arguments.iter().map(ToString::to_string).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&arguments, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (code, text(out), text(err))
    }

    #[test]
    fn greets() {
        assert_eq!(answer(&[]), (0, "hello, world\n".into(), String::new()));
        assert_eq!(
            answer(&["umpty"]),
            (0, "hello, umpty\n".into(), String::new())
        );
        assert_eq!(
            answer(&["--", "-x"]),
            (0, "hello, -x\n".into(), String::new())
        );
    }

    #[test]
    fn answers_options() {
        let version = format!("{}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(answer(&["--version"]), (0, version, String::new()));
        assert_eq!(answer(&["--help"]), (0, HELP.into(), String::new()));
        assert_eq!(answer(&["-h"]), (0, HELP.into(), String::new()));
    }

    #[test]
    fn refuses_wrong_usage() {
        for (arguments, wrong) in [(&["--nope"][..], "--nope"), (&["one", "two"], "two")] {
            let (code, out, err) = answer(arguments);
            assert_eq!((code, out.as_str()), (2, ""));
            assert!(err.contains(wrong) && err.contains("usage: "));
        }
    }

    #[test]
    fn a_closed_pipe_is_the_end_of_output() {
        for (kind, code, message) in [
            (io::ErrorKind::BrokenPipe, 0, String::new()),
            (
                io::ErrorKind::StorageFull,
                1,
                format!("{NAME}: no storage space\n"),
            ),
        ] {
            let mut err = Vec::new();
            assert_eq!(finish(&Err(kind.into()), &mut err), code);
            assert_eq!(String::from_utf8_lossy(&err), message);
        }
    }
}
