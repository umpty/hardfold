//! The command line: arguments in, output and exit code out.

use std::fmt::Display;
use std::io::{self, BufWriter, IsTerminal, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use signal_hook::consts::{SIGINT, SIGTERM};

use crate::group::{Group, Groups, group};
use crate::leftover::{self, Redundant, Removed};
use crate::limits::threads_within_open_files;
use crate::link::{Event, Stopped, link};
use crate::pattern::Pattern;
use crate::plan::{Class, Plan, Times, plan};
use crate::problem::{Note, Problem};
use crate::progress::Progress;
use crate::report::{Format, Report};
use crate::scan::{Filter, Scan, scan};
use crate::size;
use crate::status::{Status, Work};

const WRONG_USAGE: u8 = 2;
const MAX_THREADS: i64 = 256;
const KILLED_BY_SIGNAL: u8 = 128;

const HELP: &str = "\
Examples:
  hardfold find ~/Pictures
  hardfold link --dry-run ~/Pictures

Exit codes:
  0    success, with or without duplicates
  1    something could not be read, linked, removed or written, or linking was
       declined
  2    wrong usage
  130  stopped by Ctrl-C
  143  stopped by a termination signal";

const FIND_HELP: &str = "\
Files with equal content are listed together, the group with the most space to
gain first. A group starts with the file that linking would keep: one with
another name outside the paths, otherwise the oldest.

With --json every line is one group:
  size         size of one file in bytes
  reclaimable  bytes that linking would free at most. Files with other
               attributes are left alone, see link --dry-run
  files        path, device and inode of every file. Files with the same device
               and inode are hard links already. path_hex is added when a path
               is not UTF-8 and holds its exact bytes

Example:
  hardfold find --min-size 1M --exclude .git ~/Pictures";

const LINK_HELP: &str = "\
Files are linked when their content, owner, permissions, flags, access control
list and extended attributes are equal. The kept file is one with another name
outside the paths, otherwise the oldest, and all names then have its
modification time. A change to a linked file shows under each of its names.
Any other file with a name outside the paths is left alone, because linking it
would free nothing and part it from that name.

A run that was killed can leave a file whose name starts with .hardfold-. It is
removed when its content is where it belongs, and reported when it is not.

--dry-run cannot foresee what only the attempt tells: a file system without hard
links or without a way to exchange two names, the limit on links to a file, a
directory that another program locks, a single file that is mounted, and a system
that forbids links to files of another user.

With --json every line is one file:
  action      linked, would_link, removed, would_remove or distinct
  path        the file. path_hex is added when it is not UTF-8
  target      the file it is linked to or compared with, or that has the content
              of a removed one. target_hex likewise
  freed       bytes freed at most, for every action but distinct
  difference  why the file was left alone, for distinct: file system, owner,
              permissions, flags, access control list, extended attributes,
              modification time or names elsewhere

Examples:
  hardfold link --dry-run ~/Pictures
  hardfold link --yes --quiet /srv/backup";

/// Finds duplicate files in directory trees and safely replaces them by hard links
#[derive(Debug, Parser)]
#[command(name = "hardfold", version, after_help = HELP)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List groups of files with equal content
    #[command(after_help = FIND_HELP)]
    Find(Selection),
    /// Replace duplicates by hard links to one of them
    #[command(after_help = LINK_HELP)]
    Link(Link),
    /// Print the completion script for a shell
    Completions { shell: clap_complete::Shell },
    /// Print the manual page of the program or of one command
    Man { command: Option<Page> },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Page {
    Find,
    Link,
}

#[derive(Debug, Args)]
struct Link {
    #[command(flatten)]
    selection: Selection,
    /// Show what would be linked and change nothing
    #[arg(long)]
    dry_run: bool,
    /// Link without asking
    #[arg(long, short)]
    yes: bool,
    /// Link only files with the same modification time
    #[arg(long)]
    same_time: bool,
}

#[derive(Debug, Args)]
struct Selection {
    /// Directories and files to examine
    #[arg(required = true, value_name = "PATH", value_parser = PathParser)]
    paths: Vec<PathBuf>,
    /// Leave out files smaller than this, such as 4096, 64K or 1M. Empty files
    /// are always left out
    #[arg(long, value_name = "SIZE", default_value = "1", value_parser = size::parse)]
    min_size: u64,
    /// Leave out files and directories with this name. * and ? are wildcards
    #[arg(long, value_name = "NAME")]
    exclude: Vec<Pattern>,
    /// Files to read at the same time, by default one per processor and at most 8.
    /// 1 is best for a disk with moving parts
    #[arg(long, value_name = "NUMBER", value_parser = clap::value_parser!(u16).range(1..=MAX_THREADS))]
    threads: Option<u16>,
    /// Write one JSON object per line
    #[arg(long)]
    json: bool,
    /// Write only errors to stderr
    #[arg(long, short)]
    quiet: bool,
}

/// Accepts any path but the two that are mistakes.
#[derive(Clone)]
struct PathParser;

impl clap::builder::TypedValueParser for PathParser {
    type Value = PathBuf;

    fn parse_ref(
        &self,
        command: &clap::Command,
        argument: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<PathBuf, clap::Error> {
        let check = |text: &str| match text {
            "-" => {
                Err("paths are not read from standard input. Write ./- for a file with this name")
            }
            "" => Err("a path cannot be empty"),
            _ => Ok(()),
        };
        if value.len() < 2 {
            clap::builder::TypedValueParser::parse_ref(&check, command, argument, value)?;
        }
        Ok(PathBuf::from(value))
    }
}

impl Selection {
    fn threads(&self) -> NonZeroUsize {
        // More threads than this slow each other down in the kernel.
        const MOST: NonZeroUsize = NonZeroUsize::MIN.saturating_add(7);
        let asked = self
            .threads
            .and_then(|threads| NonZeroUsize::new(threads.into()));
        threads_within_open_files(asked.unwrap_or_else(|| {
            let processors = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
            processors.min(MOST)
        }))
    }

    fn report<W: Write>(&self, out: W) -> Report<W> {
        Report::new(
            out,
            if self.json {
                Format::Json
            } else {
                Format::Text
            },
        )
    }
}

/// Runs the program with the arguments of the process.
pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => return explain(&error),
    };
    let result = match cli.command {
        Command::Find(selection) => run_find(&selection),
        Command::Link(link) => run_link(&link).map_err(|failure| match failure {
            // Nobody reads on, so nobody learns that the rest was not linked.
            Failure::Output(error) if !link.dry_run => {
                complain(&format!(
                    "stopped, because the output cannot be written: {error}"
                ));
                Failure::Told
            }
            failure => failure,
        }),
        Command::Completions { shell } => print(&completions(shell)),
        Command::Man { command } => manual(command).and_then(|page| print(&page)),
    };
    match result {
        Ok(code) => code,
        Err(Failure::Told) => ExitCode::FAILURE,
        Err(Failure::Problem(problem)) => {
            complain(&problem);
            ExitCode::FAILURE
        }
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        Err(Failure::Output(error)) => {
            complain(&format!("cannot write the output: {error}"));
            ExitCode::FAILURE
        }
    }
}

/// Prints help and version to stdout, and wrong usage to stderr with the usage
/// line, which the parser leaves out for some errors.
fn explain(error: &clap::Error) -> ExitCode {
    let message = error.to_string();
    if !error.use_stderr() {
        return match io::stdout().write_all(message.as_bytes()) {
            Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
            _ => ExitCode::SUCCESS,
        };
    }
    let mut stderr = io::stderr();
    let _ = stderr.write_all(message.as_bytes());
    if !message.contains("Usage: ") {
        let _ = writeln!(stderr, "\n{}", usage());
    }
    ExitCode::from(WRONG_USAGE)
}

/// The usage line of the command that was given, or of the program.
fn usage() -> clap::builder::StyledStr {
    let mut program = Cli::command();
    program.build();
    let name = std::env::args_os().nth(1).unwrap_or_default();
    match program.find_subcommand_mut(name) {
        Some(command) => command.render_usage(),
        None => program.render_usage(),
    }
}

enum Failure {
    /// The reason is on stderr already.
    Told,
    Problem(Problem),
    Output(io::Error),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Output(error)
    }
}

/// Writes a message to stderr. There is nowhere to report a failure to do so.
fn complain(message: &impl Display) {
    let _ = writeln!(io::stderr(), "hardfold: {message}");
}

fn print(content: &[u8]) -> Result<ExitCode, Failure> {
    io::stdout().write_all(content)?;
    Ok(ExitCode::SUCCESS)
}

fn completions(shell: clap_complete::Shell) -> Vec<u8> {
    let mut script = Vec::new();
    clap_complete::generate(shell, &mut Cli::command(), "hardfold", &mut script);
    script
}

fn manual(page: Option<Page>) -> Result<Vec<u8>, Failure> {
    let mut program = Cli::command().disable_help_subcommand(true);
    program.build();
    let name = match page {
        None => None,
        Some(Page::Find) => Some("find"),
        Some(Page::Link) => Some("link"),
    };
    let command = match name.and_then(|name| program.find_subcommand(name)) {
        Some(command) => command.clone(),
        None => program,
    };
    let mut page = Vec::new();
    clap_mangen::Man::new(command).render(&mut page)?;
    Ok(page)
}

fn run_find(selection: &Selection) -> Result<ExitCode, Failure> {
    let mut code = ExitCode::SUCCESS;
    let groups = examine(selection, &mut code, |scan, _| {
        let leftovers = std::mem::take(&mut scan.leftovers);
        scan.notes.extend(
            leftovers
                .iter()
                .map(|leftover| Note::Leftover(leftover.path.to_path_buf())),
        );
    })?;
    let mut report = selection.report(BufWriter::new(io::stdout().lock()));
    for group in &groups {
        report.group(group)?;
    }
    report.finish()?;
    if !selection.quiet {
        let reclaimable = groups.iter().map(Group::reclaimable).sum();
        complain(&format!(
            "{} of equal files, {} reclaimable",
            size::count(groups.len() as u64, "group"),
            size::format(reclaimable),
        ));
    }
    Ok(code)
}

/// Scans and groups, and tells about everything that went wrong on the way.
/// `look` is shown the scan before the files are read.
fn examine(
    selection: &Selection,
    code: &mut ExitCode,
    look: impl FnOnce(&mut Scan, &Progress),
) -> Result<Vec<Group>, Failure> {
    let filter = Filter {
        min_size: selection.min_size.max(1),
        exclude: selection.exclude.clone(),
    };
    let threads = selection.threads();
    let status = Status::start(Work::Examining, !selection.quiet);
    let mut scan =
        scan(&selection.paths, &filter, threads, status.progress()).map_err(Failure::Problem)?;
    look(&mut scan, status.progress());
    let Groups { groups, problems } = group(scan.entries, threads, status.progress());
    drop(status);
    if !selection.quiet {
        scan.notes.iter().for_each(complain);
    }
    for problem in scan.problems.iter().chain(&problems) {
        complain(problem);
        *code = ExitCode::FAILURE;
    }
    Ok(groups)
}

fn run_link(link: &Link) -> Result<ExitCode, Failure> {
    let selection = &link.selection;
    let may_ask = io::stdin().is_terminal() && io::stderr().is_terminal();
    if !(link.dry_run || link.yes || may_ask) {
        complain(&"nobody to ask. Add --yes to link, or --dry-run to see what would be linked");
        return Ok(ExitCode::from(WRONG_USAGE));
    }
    let mut code = ExitCode::SUCCESS;
    let mut leftovers = Vec::new();
    let groups = examine(selection, &mut code, |scan, progress| {
        let checked = leftover::check(&scan.leftovers, &scan.entries, progress);
        leftovers = checked.redundant;
        scan.notes.extend(checked.notes);
        scan.problems.extend(checked.problems);
    })?;
    let times = if link.same_time {
        Times::MustMatch
    } else {
        Times::MayDiffer
    };
    let plan = plan(&groups, times, selection.threads());
    drop(groups);
    for problem in &plan.problems {
        complain(problem);
        code = ExitCode::FAILURE;
    }
    let mut report = selection.report(io::stdout().lock());
    for distinct in &plan.distinct {
        report.distinct(distinct)?;
    }
    let total = Total::new(&plan, &leftovers);
    if link.dry_run {
        for class in &plan.classes {
            report.would_link(class)?;
        }
        for leftover in &leftovers {
            report.would_remove(leftover)?;
        }
    } else if !(total.is_nothing() || link.yes || confirm(&total)?) {
        complain(&"nothing was changed");
        return Err(Failure::Told);
    }
    if link.dry_run || total.is_nothing() {
        report.finish()?;
        if !selection.quiet {
            complain(&total.possible());
        }
        return Ok(code);
    }
    let linked = link_all(&plan.classes, &leftovers, selection, &mut report)?;
    Ok(if linked == ExitCode::SUCCESS {
        code
    } else {
        linked
    })
}

/// How many names are linked and removed, and the space that this frees.
#[derive(Default)]
struct Total {
    links: u64,
    leftovers: u64,
    freed: u64,
}

impl Total {
    fn new(plan: &Plan, leftovers: &[Redundant]) -> Self {
        let duplicates = plan.classes.iter().flat_map(|class| &class.duplicates);
        let reclaimable: u64 = plan.classes.iter().map(Class::reclaimable).sum();
        let left_behind: u64 = leftovers.iter().map(|leftover| leftover.freed).sum();
        Self {
            links: duplicates.map(|copy| copy.paths.len() as u64).sum(),
            leftovers: leftovers.len() as u64,
            freed: reclaimable + left_behind,
        }
    }

    fn is_nothing(&self) -> bool {
        self.links == 0 && self.leftovers == 0
    }

    fn files(&self) -> String {
        size::count(self.links, "file")
    }

    fn temporary_links(&self) -> String {
        size::count(self.leftovers, "temporary link")
    }

    fn question(&self) -> String {
        let freed = size::format(self.freed);
        match (self.links, self.leftovers) {
            (_, 0) => format!("Replace {} by hard links and free {freed}?", self.files()),
            (0, _) => format!("Remove {} and free {freed}?", self.temporary_links()),
            _ => format!(
                "Replace {} by hard links, remove {} and free {freed}?",
                self.files(),
                self.temporary_links()
            ),
        }
    }

    fn possible(&self) -> String {
        let freed = size::format(self.freed);
        let files = self.files();
        if self.leftovers == 0 {
            return format!("{files} can be linked, which frees {freed}");
        }
        let links = self.temporary_links();
        format!("{files} can be linked and {links} removed, which frees {freed}")
    }

    fn done(&self) -> String {
        let freed = size::format(self.freed);
        let files = self.files();
        if self.leftovers == 0 {
            return format!("linked {files}, freed {freed}");
        }
        let links = self.temporary_links();
        format!("linked {files}, removed {links}, freed {freed}")
    }
}

fn confirm(total: &Total) -> io::Result<bool> {
    let mut stderr = io::stderr();
    write!(stderr, "{} [y/N] ", total.question())?;
    stderr.flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn link_all(
    classes: &[Class],
    leftovers: &[Redundant],
    selection: &Selection,
    report: &mut Report<impl Write>,
) -> Result<ExitCode, Failure> {
    // Until here nothing was changed, and a signal could end the program at once.
    let signal = Arc::new(AtomicUsize::new(0));
    for (number, value) in [(SIGINT, 2), (SIGTERM, 15)] {
        signal_hook::flag::register_usize(number, Arc::clone(&signal), value)?;
    }
    let status = Status::start(Work::Linking, !selection.quiet);
    let (mut done, mut failed) = (Total::default(), false);
    let should_stop = || signal.load(Ordering::Relaxed) != 0;
    let mut result = link(
        classes,
        selection.threads(),
        status.progress(),
        &should_stop,
        |event| {
            let _pause = status.pause();
            match event {
                Event::Linked {
                    path,
                    target,
                    freed,
                } => {
                    done.links += 1;
                    done.freed += freed;
                    report.linked(path, target, freed)
                }
                Event::Noted(note) => {
                    if !selection.quiet {
                        complain(&note);
                    }
                    Ok(())
                }
                Event::Failed(problem) => {
                    failed = true;
                    complain(&problem);
                    Ok(())
                }
            }
        },
    );
    for leftover in leftovers {
        if result.is_ok() && should_stop() {
            result = Err(Stopped::Asked);
        }
        if result.is_err() {
            break;
        }
        match leftover.remove(status.progress(), &should_stop) {
            Ok(Removed::Yes) => {
                done.leftovers += 1;
                done.freed += leftover.freed;
                let _pause = status.pause();
                result = report.removed(leftover).map_err(Stopped::Report);
            }
            Ok(Removed::Before) => {}
            Ok(Removed::No) => result = Err(Stopped::Asked),
            Err(problem) => {
                failed = true;
                let _pause = status.pause();
                complain(&problem);
            }
        }
    }
    drop(status);
    if !selection.quiet {
        complain(&done.done());
    }
    match result {
        Ok(()) => {
            report.finish()?;
            Ok(if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            })
        }
        Err(Stopped::Asked) => {
            let number = u8::try_from(signal.load(Ordering::Relaxed)).unwrap_or_default();
            Ok(ExitCode::from(KILLED_BY_SIGNAL + number))
        }
        Err(Stopped::Report(error)) => Err(Failure::Output(error)),
        Err(Stopped::Threads(error)) => {
            complain(&format!("cannot start a thread: {error}"));
            Err(Failure::Told)
        }
    }
}
