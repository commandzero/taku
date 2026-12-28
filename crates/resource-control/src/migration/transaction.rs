use crate::canonical::reject_symlink_components;
use crate::observe::hash;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const ACTIVE: &str = ".taku/cache/toon-migration";

#[derive(Serialize, Deserialize)]
struct Entry {
    source: PathBuf,
    destination: PathBuf,
    before: String,
    after: String,
}

pub(super) struct Change {
    entry: Entry,
    bytes: Vec<u8>,
}

impl Change {
    pub(super) fn new(
        source: PathBuf,
        destination: PathBuf,
        original: &[u8],
        bytes: Vec<u8>,
    ) -> Self {
        Self {
            entry: Entry {
                source,
                destination,
                before: hash(original),
                after: hash(&bytes),
            },
            bytes,
        }
    }
}

fn checked(root: &Path, path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_relative() && !path.starts_with(".git"),
        "invalid migration path"
    );
    let full = root.join(path);
    reject_symlink_components(root, &full)?;
    Ok(full)
}

impl Entry {
    fn verify(&self, root: &Path) -> Result<()> {
        let source = checked(root, &self.source)?;
        let destination = checked(root, &self.destination)?;
        ensure!(
            hash(&fs::read(&source)?) == self.before,
            "source changed: {}",
            source.display()
        );
        ensure!(
            source == destination || !destination.try_exists()?,
            "occupied destination: {}",
            destination.display()
        );
        Ok(())
    }

    fn publish(&self, root: &Path, dir: &Path, index: usize) -> Result<()> {
        self.verify(root)?;
        let source = root.join(&self.source);
        let backup = dir.join(format!("{index}.old"));
        fs::rename(&source, &backup)?;
        ensure!(
            hash(&fs::read(&backup)?) == self.before,
            "source changed during migration"
        );
        let staged = dir.join(format!("{index}.new"));
        fs::hard_link(staged, root.join(&self.destination))?;
        Ok(())
    }

    fn restore(&self, root: &Path, dir: &Path, index: usize) -> Result<()> {
        let backup = checked(dir, Path::new(&format!("{index}.old")))?;
        if !backup.try_exists()? {
            return Ok(());
        }
        let source = checked(root, &self.source)?;
        let dest = checked(root, &self.destination)?;
        // The backup is the original inode, possibly edited between verify and
        // rename. A failed publish must return those bytes to their owner.
        if source.try_exists()? && same_file::is_same_file(&source, &backup)? {
            return Ok(());
        }
        let staged = checked(dir, Path::new(&format!("{index}.new")))?;
        if dest.try_exists()? && same_file::is_same_file(&dest, staged)? {
            ensure!(
                hash(&fs::read(&backup)?) == self.before,
                "migration backup changed after publication"
            );
            ensure!(
                hash(&fs::read(&dest)?) == self.after,
                "cannot roll back modified {}",
                dest.display()
            );
            fs::remove_file(dest)?;
        }
        // Create exclusively so a concurrent recreation cannot be overwritten.
        // Leave the backup linked until discard, making recovery restartable.
        fs::hard_link(backup, &source)
            .with_context(|| format!("cannot restore {}", source.display()))?;
        Ok(())
    }
}

pub(super) fn recover(root: &Path) -> Result<()> {
    let dir = checked(root, Path::new(ACTIVE))?;
    if !dir.try_exists()? {
        return Ok(());
    }
    let manifest = checked(&dir, Path::new("manifest.json"))?;
    let entries: Vec<Entry> = serde_json::from_slice(&fs::read(manifest)?)?;
    for (index, entry) in entries.iter().enumerate().rev() {
        entry.restore(root, &dir, index)?;
    }
    discard(&dir)
}

// Move the entire journal out of the recovery path before deleting any backup.
fn discard(dir: &Path) -> Result<()> {
    let trash = tempfile::tempdir_in(
        dir.parent()
            .context("migration journal has no parent directory")?,
    )?;
    fs::rename(dir, trash.path().join("finished"))?;
    Ok(())
}

pub(super) fn apply(root: &Path, changes: &[Change]) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    let dir = root.join(ACTIVE);
    let stage = tempfile::tempdir_in(
        dir.parent()
            .context("migration journal has no parent directory")?,
    )?;
    for (index, change) in changes.iter().enumerate() {
        change.entry.verify(root)?;
        let file = stage.path().join(format!("{index}.new"));
        fs::write(&file, &change.bytes)?;
        fs::set_permissions(
            &file,
            fs::metadata(root.join(&change.entry.source))?.permissions(),
        )?;
    }
    let entries: Vec<_> = changes.iter().map(|c| &c.entry).collect();
    fs::write(
        stage.path().join("manifest.json"),
        serde_json::to_vec(&entries)?,
    )?;
    fs::rename(stage.path(), &dir)?;
    for (index, entry) in entries.iter().enumerate() {
        if let Err(error) = entry.publish(root, &dir, index) {
            recover(root).context("migration rollback incomplete")?;
            return Err(error).with_context(|| format!("converting {}", entry.source.display()));
        }
    }
    discard(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_preserves_an_edit_between_verification_and_rename() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let dir = root.join(ACTIVE);
        fs::create_dir_all(&dir)?;
        let first = Change::new("a.json".into(), "a.toon".into(), b"{}", b"new".to_vec());
        let second = Change::new("b.json".into(), "b.toon".into(), b"{}", b"new".to_vec());
        for (index, change) in [&first, &second].iter().enumerate() {
            fs::write(root.join(&change.entry.source), b"{}")?;
            fs::write(dir.join(format!("{index}.new")), &change.bytes)?;
        }
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&[&first.entry, &second.entry])?,
        )?;
        first.entry.publish(root, &dir, 0)?;
        second.entry.verify(root)?;
        // Crash immediately after moving an edited source into the journal.
        fs::write(root.join("b.json"), b"edited")?;
        fs::rename(root.join("b.json"), dir.join("1.old"))?;
        recover(root)?;
        ensure!(
            fs::read(root.join("b.json"))? == b"edited",
            "recovery lost the edit"
        );
        ensure!(
            fs::read(root.join("a.json"))? == b"{}",
            "recovery lost the original"
        );
        ensure!(
            !root.join("a.toon").try_exists()?,
            "converted file survived recovery"
        );
        ensure!(!dir.try_exists()?, "migration journal survived recovery");
        Ok(())
    }

    #[test]
    fn late_publish_failure_restores_resources_cache_and_config() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        fs::create_dir_all(root.join(".taku/cache"))?;
        let files = [
            ("a.json", "a.toon", "resource"),
            (
                ".taku/cache/items.yaml",
                ".taku/cache/items.yaml",
                "observations",
            ),
            (".taku/project.yaml", ".taku/project.yaml", "config"),
            // Preflight accepts a free destination, but linking into a missing parent fails.
            ("b.json", "missing/b.toon", "last"),
        ];
        let mut changes = Vec::new();
        for (source, dest, original) in files {
            fs::write(root.join(source), original)?;
            changes.push(Change::new(
                source.into(),
                dest.into(),
                original.as_bytes(),
                b"replacement".to_vec(),
            ));
        }
        let error = apply(root, &changes).unwrap_err();
        ensure!(
            error.to_string() == "converting b.json",
            "unexpected error: {error:#}"
        );
        for (source, _, original) in files {
            ensure!(
                fs::read_to_string(root.join(source))? == original,
                "failed to restore {source}"
            );
        }
        ensure!(
            !root.join("a.toon").try_exists()?,
            "converted file survived rollback"
        );
        ensure!(
            !root.join(ACTIVE).try_exists()?,
            "migration journal survived rollback"
        );
        Ok(())
    }

    #[test]
    fn interrupted_publish_restores_originals() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join(ACTIVE);
        fs::create_dir_all(&dir).unwrap();
        let change = Change::new("a.json".into(), "a.toon".into(), b"{}", b"new".to_vec());
        fs::write(root.join("a.json"), b"{}").unwrap();
        fs::write(dir.join("0.new"), &change.bytes).unwrap();
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&[&change.entry]).unwrap(),
        )
        .unwrap();
        change.entry.publish(root, &dir, 0).unwrap();
        recover(root).unwrap();
        assert_eq!(fs::read(root.join("a.json")).unwrap(), b"{}");
        assert!(!root.join("a.toon").exists());
        assert!(!dir.exists());
    }
}
