#![deny(unsafe_code)]

//! Finds files with equal content and replaces the extra copies by hard links.
//!
//! [`scan::scan`] lists the files of a tree, [`group::group`] finds the equal
//! ones, [`plan::plan`] decides which of them may share a link, and
//! [`link::link`] replaces them. [`leftover`] cleans up after a run that was
//! killed. Only [`cli`] prints. The other modules return results, problems and
//! notes.

pub mod cli;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("hardfold supports Linux and macOS");

mod acl;
mod attributes;
mod file;
pub mod group;
pub mod leftover;
mod limits;
pub mod link;
mod opened;
mod parallel;
pub mod pattern;
pub mod plan;
pub mod problem;
pub mod progress;
mod report;
pub mod scan;
pub mod size;
mod status;

pub use attributes::Difference;
pub use file::{Copy, FilePath, Stamp};
