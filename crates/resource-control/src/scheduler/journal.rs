use super::storage::{publish, sync_parent};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub(super) struct JournalFile {
    path: PathBuf,
    lock: File,
    existing: Option<JournalState>,
    new_plan: bool,
}

pub(super) struct PushJournal {
    path: PathBuf,
    _lock: File,
    state: Mutex<JournalState>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct JournalState {
    schema_version: u32,
    binding: String,
    total: usize,
    completed: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    in_flight: BTreeSet<String>,
}

pub(crate) fn check_migration(root: &Path, environment: &str) -> Result<()> {
    let path = root
        .join(".taku/journals")
        .join(environment)
        .join("push.yaml");
    crate::canonical::reject_symlink_components(root, &path)?;
    if let Some(state) = JournalState::load(&path)? {
        state.check_in_flight()?;
        if state.completed.len() < state.total {
            bail!("incomplete Push Journal in {environment}");
        }
    }
    Ok(())
}

impl JournalFile {
    pub(super) fn open(root: &Path, environment: &str, new_plan: bool) -> Result<Self> {
        let journals = root.join(".taku/journals");
        let directory = journals.join(environment);
        fs::create_dir_all(&directory).context("cannot create Push Journal directory")?;
        let lock = lock_journal(&directory)?;
        let path = directory.join("push.yaml");
        sync_parent(&journals).context("cannot sync Push Journal root")?;
        sync_parent(&directory).context("cannot sync Push Journal Environment")?;
        // Settle a previous rename before using the visible journal for a retry.
        sync_parent(&path).context("cannot sync Push Journal directory")?;
        let existing = JournalState::load(&path)?;
        if !new_plan && let Some(state) = &existing {
            state.check_in_flight()?;
        }
        Ok(Self {
            path,
            lock,
            existing,
            new_plan,
        })
    }

    pub(super) fn prepare(self, binding: String, total: usize) -> Result<PushJournal> {
        let state = match self.existing {
            Some(existing) if existing.binding == binding && existing.in_flight.is_empty() => {
                existing
            }
            Some(existing) if existing.completed.len() < existing.total && !self.new_plan => {
                bail!(
                    "an incomplete Push Journal has different inputs; repeat with --new-plan to replace it explicitly"
                );
            }
            _ => JournalState::create(&self.path, binding, total)?,
        };
        Ok(PushJournal {
            path: self.path,
            _lock: self.lock,
            state: Mutex::new(state),
        })
    }
}

impl PushJournal {
    fn state(&self) -> Result<std::sync::MutexGuard<'_, JournalState>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("Push Journal lock poisoned"))
    }

    pub(super) fn completed(&self, key: &str) -> Result<bool> {
        Ok(self.state()?.completed.contains_key(key))
    }

    pub(super) fn begin(&self, keys: &[String]) -> Result<()> {
        self.update(
            |state| state.in_flight.extend(keys.iter().cloned()),
            sync_parent,
        )
    }

    pub(super) fn finish(&self, keys: &[String], completed: bool) -> Result<()> {
        self.update(|state| state.finish(keys, completed), sync_parent)
    }

    fn update(
        &self,
        change: impl FnOnce(&mut JournalState),
        sync: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        let mut state = self.state()?;
        let mut updated = state.clone();
        change(&mut updated);
        updated.publish(&self.path)?;
        // A rename updates the visible journal even if syncing the directory fails.
        *state = updated;
        sync(&self.path).context("cannot sync Push Journal directory")
    }
}

impl JournalState {
    fn create(path: &Path, binding: String, total: usize) -> Result<Self> {
        let state = Self {
            schema_version: crate::SCHEMA_VERSION,
            binding,
            total,
            completed: BTreeMap::new(),
            in_flight: BTreeSet::new(),
        };
        state.publish(path)?;
        sync_parent(path).context("cannot sync Push Journal directory")?;
        Ok(state)
    }

    fn finish(&mut self, keys: &[String], completed: bool) {
        for key in keys {
            self.in_flight.remove(key);
            if completed {
                self.completed.insert(key.clone(), "success".into());
            }
        }
    }

    fn load(path: &Path) -> Result<Option<Self>> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("cannot read Push Journal"),
        };
        let state: Self = serde_yaml::from_str(&text).context("invalid Push Journal")?;
        if state.schema_version != crate::SCHEMA_VERSION {
            bail!(
                "unsupported Push Journal schema version {}",
                state.schema_version
            );
        }
        Ok(Some(state))
    }

    fn check_in_flight(&self) -> Result<()> {
        if !self.in_flight.is_empty() {
            let keys = self
                .in_flight
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "Push Journal has unconfirmed local completion for {keys}; reconcile with the Target before using --new-plan"
            );
        }
        Ok(())
    }

    fn publish(&self, path: &Path) -> Result<()> {
        publish(path, &serde_yaml::to_string(self)?).context("cannot replace Push Journal")
    }
}

fn lock_journal(directory: &Path) -> Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("push.lock"))
        .context("cannot open Push Journal lock")?;
    lock.try_lock()
        .context("cannot lock Push Journal; check for another running Push")?;
    Ok(lock)
}

#[cfg(test)]
mod tests {
    use super::{JournalFile, JournalState};
    use anyhow::bail;

    #[test]
    fn journal_tracks_published_state_when_directory_sync_fails() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".taku")).unwrap();
        let journal = JournalFile::open(root.path(), "dev", false)
            .unwrap()
            .prepare("plan".into(), 1)
            .unwrap();
        let keys = ["resource:write".into()];
        journal.begin(&keys).unwrap();

        let result = journal.update(
            |state| state.finish(&keys, false),
            |_| bail!("injected directory sync failure"),
        );
        assert!(format!("{:#}", result.unwrap_err()).contains("injected directory sync failure"));
        assert!(journal.state.lock().unwrap().in_flight.is_empty());
        let visible = JournalState::load(&journal.path).unwrap().unwrap();
        assert!(visible.in_flight.is_empty());
        drop(journal);

        // A new Push flushes the directory before reusing the journal.
        let reloaded = JournalFile::open(root.path(), "dev", false).unwrap();
        assert!(reloaded.existing.unwrap().in_flight.is_empty());
    }
}
