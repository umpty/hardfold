use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::scan::{Filter, scan};

const OLD: &str = "equal content";
const NEW: &str = "newer content";

/// Runs `replace` for two equal files `keep` and `duplicate`, and calls
/// `interfere` with their directory at `moment`.
fn replace_while(
    moment: Moment,
    interfere: impl Fn(&Path),
) -> (TempDir, Result<Replaced, Problem>) {
    let directory = TempDir::new().unwrap();
    for name in ["keep", "duplicate"] {
        fs::write(directory.path().join(name), OLD).unwrap();
    }
    let copies = ["keep", "duplicate"].map(|name| copy(&directory.path().join(name)));
    let mut keep = Opened::new(&copies[0]).unwrap();
    let mut duplicate = Opened::new(&copies[1]).unwrap();
    let names = Names::new();
    let path = &copies[1].paths[0];
    let tried = try_exchange(&mut keep, &mut duplicate, path, &names);
    assert_eq!(tried.unwrap(), Replaced::Yes);
    let result = replace(&mut keep, &mut duplicate, path, 1, &names, |now| {
        if now == moment {
            interfere(directory.path());
        }
    });
    (directory, result)
}

fn copy(path: &Path) -> Copy {
    let filter = Filter {
        min_size: 0,
        exclude: Vec::new(),
    };
    let found = scan(
        &[path.to_owned()],
        &filter,
        NonZeroUsize::MIN,
        &Progress::default(),
    )
    .unwrap();
    let entry = &found.entries[0];
    Copy {
        paths: vec![entry.path.clone()],
        stamp: entry.stamp,
        links: entry.links,
        temporary: 0,
        space: entry.space,
    }
}

fn contents(directory: &TempDir) -> Vec<(String, String)> {
    let mut contents: Vec<_> = fs::read_dir(directory.path())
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

fn files(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|(name, content)| ((*name).to_owned(), (*content).to_owned()))
        .collect()
}

fn save_by_rename(path: &Path) {
    let temporary = path.with_extension("saving");
    fs::write(&temporary, NEW).unwrap();
    fs::rename(temporary, path).unwrap();
}

const UNTIL_EXCHANGE: [Moment; 2] = [Moment::BeforeLink, Moment::BeforeExchange];

#[test]
fn replaces_an_untouched_file() {
    let (directory, result) = replace_while(Moment::BeforeLink, |_| ());
    assert_eq!(result.unwrap(), Replaced::Yes);
    assert_eq!(
        contents(&directory),
        files(&[("duplicate", OLD), ("keep", OLD)])
    );
    let copies = ["keep", "duplicate"].map(|name| copy(&directory.path().join(name)));
    assert!(copies[0].stamp.is_same_file(&copies[1].stamp));
}

#[test]
fn keeps_a_duplicate_that_is_written_to() {
    for moment in UNTIL_EXCHANGE {
        let (directory, result) = replace_while(moment, |directory| {
            fs::write(directory.join("duplicate"), NEW).unwrap();
        });
        assert!(matches!(result, Err(Problem::Changed { .. })), "{moment:?}");
        assert_eq!(
            contents(&directory),
            files(&[("duplicate", NEW), ("keep", OLD)]),
            "{moment:?}"
        );
    }
}

#[test]
fn keeps_a_duplicate_that_is_saved_by_renaming() {
    for moment in UNTIL_EXCHANGE {
        let (directory, result) = replace_while(moment, |directory| {
            save_by_rename(&directory.join("duplicate"));
        });
        assert!(matches!(result, Err(Problem::Changed { .. })), "{moment:?}");
        assert_eq!(
            contents(&directory),
            files(&[("duplicate", NEW), ("keep", OLD)]),
            "{moment:?}"
        );
    }
    let (directory, result) = replace_while(Moment::AfterExchange, |directory| {
        save_by_rename(&directory.join("duplicate"));
    });
    assert_eq!(result.unwrap(), Replaced::Yes);
    assert_eq!(
        contents(&directory),
        files(&[("duplicate", NEW), ("keep", OLD)])
    );
}

#[test]
fn keeps_the_old_content_when_the_kept_file_changes() {
    for moment in UNTIL_EXCHANGE {
        for change in [|path: &Path| fs::write(path, NEW).unwrap(), save_by_rename] {
            let (directory, result) =
                replace_while(moment, |directory| change(&directory.join("keep")));
            let Ok(Replaced::Yes) = result else {
                assert!(
                    matches!(
                        result,
                        Err(Problem::Changed { .. } | Problem::KeptChanged { .. })
                    ),
                    "{moment:?}"
                );
                assert_eq!(
                    contents(&directory),
                    files(&[("duplicate", OLD), ("keep", NEW)]),
                    "{moment:?}"
                );
                continue;
            };
            // A new file under the name of the kept one does not touch the old one.
            assert_eq!(
                contents(&directory),
                files(&[("duplicate", OLD), ("keep", NEW)]),
                "{moment:?}"
            );
        }
    }
}

#[test]
fn puts_a_file_back_that_is_written_to_through_an_open_handle() {
    let handle = std::cell::RefCell::new(None::<File>);
    let (directory, result) = replace_while(Moment::BeforeExchange, |directory| {
        *handle.borrow_mut() = Some(
            File::options()
                .append(true)
                .open(directory.join("duplicate"))
                .unwrap(),
        );
        handle
            .borrow_mut()
            .as_mut()
            .unwrap()
            .write_all(b"!")
            .unwrap();
    });
    assert!(matches!(result, Err(Problem::Changed { .. })));
    handle
        .borrow_mut()
        .as_mut()
        .unwrap()
        .write_all(b"!")
        .unwrap();
    let expected = format!("{OLD}!!");
    assert_eq!(
        contents(&directory),
        files(&[("duplicate", &expected), ("keep", OLD)])
    );
}

#[test]
fn keeps_the_newest_of_two_saves_during_the_exchange() {
    let (directory, result) = replace_while(Moment::BeforeExchange, |directory| {
        fs::write(directory.join("duplicate"), "first save").unwrap();
    });
    assert!(result.is_err());
    let duplicate = directory.path().join("duplicate");
    assert_eq!(fs::read_to_string(&duplicate).unwrap(), "first save");

    let copies = ["keep", "duplicate"].map(|name| copy(&directory.path().join(name)));
    let keep = Opened::new(&copies[0]).unwrap();
    let path = &copies[1].paths[0];
    let parent = path.open_directory().unwrap();
    let spare = Spare::of_kept(&keep, &parent, path, "spare".to_owned());
    let spare = spare.unwrap().unwrap();
    exchange(&parent, &spare.name, &path.name).unwrap();
    save_by_rename(&duplicate);
    put_back(&parent, &keep, path, spare).unwrap();
    assert_eq!(
        contents(&directory),
        files(&[("duplicate", NEW), ("keep", OLD)])
    );
}

#[test]
fn leaves_a_removed_duplicate_removed() {
    for moment in UNTIL_EXCHANGE {
        let (directory, result) = replace_while(moment, |directory| {
            fs::remove_file(directory.join("duplicate")).unwrap();
        });
        assert!(result.is_err());
        assert_eq!(contents(&directory), files(&[("keep", OLD)]), "{moment:?}");
    }
}

#[test]
fn does_not_link_a_file_whose_permissions_change() {
    use std::os::unix::fs::PermissionsExt;
    for moment in UNTIL_EXCHANGE {
        let (_directory, result) = replace_while(moment, |directory| {
            fs::set_permissions(directory.join("keep"), fs::Permissions::from_mode(0o600)).unwrap();
        });
        assert!(
            matches!(
                result,
                Err(Problem::Changed { .. } | Problem::KeptChanged { .. })
            ),
            "{moment:?}"
        );
    }
}

#[test]
fn names_both_files_when_the_kept_one_changes_after_the_exchange() {
    // At that moment both names are the same file.
    for name in ["duplicate", "keep"] {
        let (directory, result) = replace_while(Moment::AfterExchange, |directory| {
            fs::write(directory.join(name), NEW).unwrap();
        });
        assert!(matches!(result, Err(Problem::KeptChanged { .. })));
        assert_eq!(
            contents(&directory),
            files(&[("duplicate", OLD), ("keep", NEW)])
        );
    }
}

#[test]
fn gives_nobody_rights_that_were_added_during_the_exchange() {
    use std::os::unix::fs::PermissionsExt;
    let (directory, result) = replace_while(Moment::AfterExchange, |directory| {
        fs::set_permissions(directory.join("keep"), fs::Permissions::from_mode(0o666)).unwrap();
    });
    assert!(matches!(result, Err(Problem::Changed { .. })));
    let mode = |name: &str| copy(&directory.path().join(name)).stamp.mode & 0o777;
    assert_ne!(mode("duplicate"), 0o666);
}

#[test]
fn fails_when_the_temporary_link_is_removed() {
    let (directory, result) = replace_while(Moment::BeforeExchange, |directory| {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if crate::leftover::is_temporary(&entry.file_name()) {
                fs::remove_file(entry.path()).unwrap();
            }
        }
    });
    assert!(result.is_err());
    assert_eq!(
        contents(&directory),
        files(&[("duplicate", OLD), ("keep", OLD)])
    );
}

#[test]
fn shows_that_it_works_in_a_directory() {
    let name = Path::new("keep").file_name().unwrap();
    let (directory, _) = replace_while(Moment::BeforeExchange, |directory| {
        let path = FilePath::new(directory.into(), name.into());
        assert!(crate::leftover::is_in_use(&path).unwrap());
    });
    let path = FilePath::new(directory.path().into(), name.into());
    assert!(!crate::leftover::is_in_use(&path).unwrap());
}

#[test]
fn reports_once_that_the_kept_file_changed() {
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second", "third"] {
        fs::write(path(name), OLD).unwrap();
        let file = File::open(path(name)).unwrap();
        file.set_modified(std::time::UNIX_EPOCH).unwrap();
    }
    let [keep, second, third] = ["keep", "second", "third"].map(|name| copy(&path(name)));
    let class = Class {
        keep,
        duplicates: vec![second, third],
    };
    let reports = std::cell::Cell::new(0);
    fs::write(path("keep"), NEW).unwrap();
    let progress = Progress::default();
    link(&[class], NonZeroUsize::MIN, &progress, &|| false, |event| {
        assert!(matches!(event, Event::Failed(Problem::Changed { .. })));
        reports.set(reports.get() + 1);
        Ok(())
    })
    .unwrap();
    assert_eq!(reports.get(), 1);
    let expected = files(&[("keep", NEW), ("second", OLD), ("third", OLD)]);
    assert_eq!(contents(&directory), expected);
}

#[test]
fn stops_when_asked_and_leaves_the_rest() {
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second"] {
        fs::write(path(name), OLD).unwrap();
    }
    let [keep, second] = ["keep", "second"].map(|name| copy(&path(name)));
    let class = Class {
        keep,
        duplicates: vec![second],
    };
    let result = link(
        &[class],
        NonZeroUsize::MIN,
        &Progress::default(),
        &|| true,
        |_| Ok(()),
    );
    assert!(matches!(result, Err(Stopped::Asked)));
    assert!(
        !copy(&path("keep"))
            .stamp
            .is_same_file(&copy(&path("second")).stamp)
    );
}

/// ext4 allows 65,000 links to a file.
#[cfg(target_os = "linux")]
#[test]
fn starts_a_new_file_when_the_kept_one_is_full() {
    const MORE_THAN_EXT4_ALLOWS: u32 = 65_100;
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    fs::create_dir(path("links")).unwrap();
    for name in ["keep", "second", "third"] {
        fs::write(path(name), OLD).unwrap();
    }
    for number in 0..MORE_THAN_EXT4_ALLOWS {
        if fs::hard_link(path("keep"), path("links").join(number.to_string())).is_err() {
            break;
        }
    }
    let [keep, second, third] = ["keep", "second", "third"].map(|name| copy(&path(name)));
    let class = Class {
        keep,
        duplicates: vec![second, third],
    };
    let mut linked = 0;
    let progress = Progress::default();
    link(&[class], NonZeroUsize::MIN, &progress, &|| false, |event| {
        match event {
            Event::Linked { .. } => linked += 1,
            Event::Noted(Note::Full { path, .. }) => assert!(path.ends_with("second")),
            Event::Noted(note) => panic!("{note}"),
            Event::Failed(problem) => panic!("{problem}"),
        }
        Ok(())
    })
    .unwrap();
    assert!(linked > 0);
    assert!(
        copy(&path("second"))
            .stamp
            .is_same_file(&copy(&path("third")).stamp)
    );
}

/// Changes a file and sets its old modification time again.
fn edit_secretly(path: &Path, content: &str) {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, content).unwrap();
    let file = File::options().write(true).open(path).unwrap();
    file.set_modified(modified).unwrap();
}

/// Links `second`, which is also called `third`, to `keep` after `interfere` was
/// called between the comparison and the link. Returns the problem.
fn link_after(interfere: impl Fn(&Path)) -> (TempDir, Option<Problem>) {
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second"] {
        fs::write(path(name), OLD).unwrap();
    }
    fs::hard_link(path("second"), path("third")).unwrap();
    let [keep, mut second, third] = ["keep", "second", "third"].map(|name| copy(&path(name)));
    second.paths.extend(third.paths);
    let progress = Progress::default();
    let (events, _received) = mpsc::sync_channel(QUEUE);
    let worker = Worker {
        comparer: Comparer::new(),
        progress: &progress,
        should_stop: &|| false,
        events,
        run: &Run::new(),
    };
    let mut keep = Opened::new(&keep).unwrap();
    let duplicate = Opened::new(&second).unwrap();
    interfere(directory.path());
    let problem = worker.link_copy(&mut keep, duplicate).err();
    drop(keep);
    (directory, problem)
}

#[test]
fn sees_an_edit_that_keeps_the_modification_time() {
    let (directory, problem) = link_after(|directory| edit_secretly(&directory.join("third"), NEW));
    assert!(matches!(problem, Some(Problem::Changed { .. })));
    let expected = files(&[("keep", OLD), ("second", NEW), ("third", NEW)]);
    assert_eq!(contents(&directory), expected);

    let (directory, problem) = link_after(|directory| edit_secretly(&directory.join("keep"), NEW));
    assert!(matches!(problem, Some(Problem::Changed { .. })));
    let expected = files(&[("keep", NEW), ("second", OLD), ("third", OLD)]);
    assert_eq!(contents(&directory), expected);
}

#[test]
fn leaves_a_file_alone_that_got_another_name() {
    let (directory, problem) = link_after(|directory| {
        fs::hard_link(directory.join("second"), directory.join("fourth")).unwrap();
    });
    assert!(matches!(problem, Some(Problem::Changed { .. })));
    let inode = |name: &str| copy(&directory.path().join(name)).stamp.inode;
    assert_eq!(inode("second"), inode("fourth"));
    assert_eq!(inode("third"), inode("fourth"));

    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second"] {
        fs::write(path(name), OLD).unwrap();
    }
    let [keep, second] = ["keep", "second"].map(|name| copy(&path(name)));
    fs::hard_link(path("second"), path("later")).unwrap();
    let class = Class {
        keep,
        duplicates: vec![second],
    };
    let mut problems = 0;
    link(
        &[class],
        NonZeroUsize::MIN,
        &Progress::default(),
        &|| false,
        |event| {
            assert!(matches!(event, Event::Failed(Problem::Changed { .. })));
            problems += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(problems, 1);
    let inode = |name: &str| copy(&path(name)).stamp.inode;
    assert_eq!(inode("second"), inode("later"));
    assert_ne!(inode("second"), inode("keep"));
}

#[test]
fn goes_on_with_the_others_when_one_duplicate_changes() {
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second", "third"] {
        fs::write(path(name), OLD).unwrap();
    }
    let [keep, second, third] = ["keep", "second", "third"].map(|name| copy(&path(name)));
    fs::hard_link(path("second"), path("later")).unwrap();
    let class = Class {
        keep,
        duplicates: vec![second, third],
    };
    let mut linked = Vec::new();
    link(
        &[class],
        NonZeroUsize::MIN,
        &Progress::default(),
        &|| false,
        |event| {
            if let Event::Linked { path, .. } = event {
                linked.push(path.name.clone());
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(linked, ["third"]);
}
