//! Publish local provisioning files with the enrollment group's permissions.
use std::path::Path;

use anyhow::Result;
use drex_participant::files::save_with_mode;

pub use drex_participant::files::{lock_directory, private_dir, save};

pub(crate) fn save_enrollment(path: &Path, bytes: &[u8]) -> Result<()> {
    save_with_mode(path, bytes, 0o640)
}
