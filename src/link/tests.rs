use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use tempfile::TempDir;

use super::*;
use crate::file::Copy;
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
    let result = replace(&mut keep, &mut duplicate, &copies[1].paths[0], |now| {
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
                assert!(matches!(result, Err(Problem::Changed { .. })), "{moment:?}");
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
    let spare = Spare::new(&keep, &parent, path).unwrap();
    exchange(&parent, path, &spare).unwrap();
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
        assert!(matches!(result, Err(Problem::Changed { .. })), "{moment:?}");
    }
}

#[test]
fn renames_over_the_duplicate_where_names_cannot_be_exchanged() {
    for is_changed in [false, true] {
        let directory = TempDir::new().unwrap();
        for name in ["keep", "duplicate"] {
            fs::write(directory.path().join(name), OLD).unwrap();
        }
        let copies = ["keep", "duplicate"].map(|name| copy(&directory.path().join(name)));
        let mut keep = Opened::new(&copies[0]).unwrap();
        let mut duplicate = Opened::new(&copies[1]).unwrap();
        let path = &copies[1].paths[0];
        let parent = path.open_directory().unwrap();
        let spare = Spare::new(&keep, &parent, path).unwrap();
        if is_changed {
            save_by_rename(&directory.path().join("duplicate"));
        }
        let result = overwrite(&mut keep, &mut duplicate, path, spare);
        let content = if is_changed { NEW } else { OLD };
        assert_eq!(result.is_ok(), !is_changed);
        assert_eq!(
            contents(&directory),
            files(&[("duplicate", content), ("keep", OLD)])
        );
    }
}

#[test]
fn avoids_a_temporary_name_that_is_taken() {
    let taken = format!(".hardfold-{}-0", std::process::id());
    let (directory, result) = replace_while(Moment::BeforeLink, |directory| {
        fs::write(directory.join(&taken), "someone else's").unwrap();
    });
    assert_eq!(result.unwrap(), Replaced::Yes);
    assert_eq!(
        contents(&directory),
        files(&[
            (&taken, "someone else's"),
            ("duplicate", OLD),
            ("keep", OLD)
        ])
    );
}

#[test]
fn reports_once_that_the_kept_file_changed() {
    let directory = TempDir::new().unwrap();
    let path = |name: &str| directory.path().join(name);
    for name in ["keep", "second", "third"] {
        fs::write(path(name), OLD).unwrap();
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
        assert!(matches!(event, Event::Linked { .. }), "{event:?}");
        linked += 1;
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
