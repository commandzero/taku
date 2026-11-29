use anyhow::{Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

pub(super) fn publish(path: &Path, contents: &str) -> Result<()> {
    let staging = path.with_extension("next");
    let mut file = File::create(&staging).context("cannot open staging file")?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    drop(file);
    fs::rename(staging, path).context("cannot replace file")
}

pub(super) fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let parent = path.parent().context("cannot locate parent directory")?;
        File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
