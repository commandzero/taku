use anyhow::{Context, Result, bail};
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
    sync_directory(path.parent().context("cannot locate parent directory")?)
}

pub(super) fn sync_resource(path: &Path) -> Result<()> {
    sync_resource_contents(path)?;
    sync_parent(path)
}

fn sync_resource_contents(path: &Path) -> Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_file() {
        File::options().write(true).open(path)?.sync_all()?;
        return Ok(());
    }
    if !kind.is_dir() {
        bail!("cannot sync a Resource that is neither a file nor a directory");
    }
    for entry in fs::read_dir(path)? {
        sync_resource_contents(&entry?.path())?;
    }
    sync_directory(path)
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
