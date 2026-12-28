//! Nothing is ever written in the user's folder on this system: `plan_in_place` refuses first.

use std::io::{Error, ErrorKind, Result};
use std::path::Path;

pub struct Found {
    pub bytes: Vec<u8>,
    pub perm: u32,
}

#[allow(dead_code)]
pub enum Look {
    Absent,
    File(Found),
    Folder,
    Beneath(String),
    Link,
    Other,
}

fn unsupported<T>() -> Result<T> {
    Err(Error::from(ErrorKind::Unsupported))
}

pub fn look(_: &Path, _: &str) -> Result<Look> {
    unsupported()
}

pub fn put(_: &Path, _: &str, _: &str, _: &[u8], _: Option<u32>, _: bool, _: bool) -> Result<()> {
    unsupported()
}

pub fn remove(_: &Path, _: &str) -> Result<()> {
    unsupported()
}

pub fn sweep(_: &Path, _: &str, _: &str) -> Result<()> {
    unsupported()
}

pub fn remove_folder(_: &Path, _: &str) -> Result<()> {
    unsupported()
}
