//! Projects whose files a test gives by their paths.

use std::io;

use altium_tools::DocumentTime;
use altium_tools::project::{OpenedProject, ProjectOptions, open_project};
use ecad_model::Design;

/// Opens the project file `bytes`, whose documents `load` gives, or says why it cannot.
pub fn open(
    path: &str,
    bytes: &[u8],
    options: &ProjectOptions,
    mut load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> OpenedProject {
    let mut files = |asked: &str| -> io::Result<Option<Vec<u8>>> {
        if asked == path {
            return Ok(Some(bytes.to_vec()));
        }
        load(asked).map(Some).map_err(io::Error::other)
    };
    open_project(path, options, &mut files).expect("the project file is there")
}

/// The design of [`open`] with default options.
#[allow(dead_code, reason = "not every test file needs it")]
pub fn read_project(
    path: &str,
    bytes: &[u8],
    load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Design {
    read_project_at(path, bytes, &DocumentTime::default(), load)
}

/// [`read_project`] at a time.
#[allow(dead_code, reason = "not every test file needs it")]
pub fn read_project_at(
    path: &str,
    bytes: &[u8],
    time: &DocumentTime,
    load: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Design {
    let mut options = ProjectOptions::default();
    options.read.time = time.clone();
    open(path, bytes, &options, load).loaded.design
}
