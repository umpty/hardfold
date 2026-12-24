use std::fmt::Write as _;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;

use serde::Serialize;

use crate::attributes::Difference;
use crate::file::{Copy, FilePath};
use crate::group::Group;
use crate::leftover::Redundant;
use crate::plan::{Class, Distinct};
use crate::problem::escape;
use crate::size;

/// How results are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    Text,
    Json,
}

/// A path in JSON. `path_hex` holds the exact bytes when they are not UTF-8,
/// and `path` is then an approximation.
#[derive(Serialize)]
struct JsonPath {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
}

impl From<&FilePath> for JsonPath {
    fn from(path: &FilePath) -> Self {
        let path = path.to_path_buf();
        let path_hex = path.to_str().is_none().then(|| {
            let bytes = path.as_os_str().as_bytes();
            bytes.iter().fold(String::new(), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
        });
        Self {
            path: path.to_string_lossy().into_owned(),
            path_hex,
        }
    }
}

#[derive(Serialize)]
struct JsonGroup {
    size: u64,
    reclaimable: u64,
    files: Vec<JsonFile>,
}

#[derive(Serialize)]
struct JsonFile {
    #[serde(flatten)]
    path: JsonPath,
    device: u64,
    inode: u64,
}

/// One line of `link --json`.
#[derive(Serialize)]
struct JsonAction {
    action: &'static str,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_hex: Option<String>,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_hex: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    freed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    difference: Option<String>,
}

impl JsonAction {
    fn new(action: &'static str, path: &FilePath, target: &FilePath) -> Self {
        let (path, target) = (JsonPath::from(path), JsonPath::from(target));
        Self {
            action,
            path: path.path,
            path_hex: path.path_hex,
            target: target.path,
            target_hex: target.path_hex,
            freed: None,
            difference: None,
        }
    }
}

/// Writes results in the format that was asked for.
pub(crate) struct Report<W> {
    out: W,
    format: Format,
}

impl<W: Write> Report<W> {
    pub(crate) fn new(out: W, format: Format) -> Self {
        Self { out, format }
    }

    pub(crate) fn finish(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    pub(crate) fn group(&mut self, group: &Group) -> io::Result<()> {
        match self.format {
            Format::Text => self.group_text(group),
            Format::Json => self.json(&JsonGroup {
                size: group.size(),
                reclaimable: group.reclaimable(),
                files: group.copies.iter().flat_map(json_files).collect(),
            }),
        }
    }

    fn group_text(&mut self, group: &Group) -> io::Result<()> {
        writeln!(
            self.out,
            "{} files of {}, {} reclaimable",
            group.copies.len(),
            size::format(group.size()),
            size::format(group.reclaimable()),
        )?;
        for copy in &group.copies {
            for (index, path) in copy.paths.iter().enumerate() {
                let suffix = if index == 0 {
                    ""
                } else {
                    " (hard link to the line above)"
                };
                writeln!(self.out, "  {}{suffix}", escape(path.to_path_buf()))?;
            }
        }
        writeln!(self.out)
    }

    pub(crate) fn linked(
        &mut self,
        path: &FilePath,
        target: &FilePath,
        freed: u64,
    ) -> io::Result<()> {
        self.link("linked", path, target, freed)
    }

    pub(crate) fn would_link(&mut self, class: &Class) -> io::Result<()> {
        for copy in &class.duplicates {
            for (index, path) in copy.paths.iter().enumerate() {
                self.link(
                    "would_link",
                    path,
                    &class.keep.paths[0],
                    copy.freed_by(index),
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn removed(&mut self, leftover: &Redundant) -> io::Result<()> {
        self.remove("removed", leftover)
    }

    pub(crate) fn would_remove(&mut self, leftover: &Redundant) -> io::Result<()> {
        self.remove("would_remove", leftover)
    }

    fn remove(&mut self, action: &'static str, leftover: &Redundant) -> io::Result<()> {
        self.change(
            action,
            &leftover.path,
            "with the content of",
            &leftover.target,
            leftover.freed,
        )
    }

    fn link(
        &mut self,
        action: &'static str,
        path: &FilePath,
        target: &FilePath,
        freed: u64,
    ) -> io::Result<()> {
        self.change(action, path, "to", target, freed)
    }

    fn change(
        &mut self,
        action: &'static str,
        path: &FilePath,
        relation: &str,
        target: &FilePath,
        freed: u64,
    ) -> io::Result<()> {
        match self.format {
            Format::Text => self.text(&action.replace('_', " "), path, relation, target),
            Format::Json => self.json(&JsonAction {
                freed: Some(freed),
                ..JsonAction::new(action, path, target)
            }),
        }
    }

    pub(crate) fn distinct(&mut self, distinct: &Distinct) -> io::Result<()> {
        let Distinct {
            path,
            other,
            difference,
        } = distinct;
        match self.format {
            Format::Text => {
                let relation = match difference {
                    Difference::NamesElsewhere => {
                        "with a name outside the paths and the content of".to_owned()
                    }
                    difference => format!("with other {difference} than"),
                };
                self.text("left alone", path, &relation, other)
            }
            Format::Json => self.json(&JsonAction {
                difference: Some(difference.to_string()),
                ..JsonAction::new("distinct", path, other)
            }),
        }
    }

    fn text(
        &mut self,
        action: &str,
        path: &FilePath,
        relation: &str,
        target: &FilePath,
    ) -> io::Result<()> {
        let (path, target) = (escape(path.to_path_buf()), escape(target.to_path_buf()));
        writeln!(self.out, "{action} {path} {relation} {target}")
    }

    fn json(&mut self, value: &impl Serialize) -> io::Result<()> {
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        self.out.write_all(&line)
    }
}

fn json_files(copy: &Copy) -> impl Iterator<Item = JsonFile> {
    copy.paths.iter().map(|path| JsonFile {
        path: path.into(),
        device: copy.stamp.device,
        inode: copy.stamp.inode,
    })
}
