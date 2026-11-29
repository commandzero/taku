use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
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

impl JournalFile {
    pub(super) fn open(root: &Path, environment: &str, new_plan: bool) -> Result<Self> {
        let directory = root.join(".taku/journals").join(environment);
        fs::create_dir_all(&directory).context("cannot create Push Journal directory")?;
        let lock = lock_journal(&directory)?;
        let path = directory.join("push.yaml");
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
    pub(super) fn completed(&self, key: &str) -> bool {
        self.state.lock().unwrap().completed.contains_key(key)
    }

    pub(super) fn begin(&self, keys: &[String]) -> Result<()> {
        self.update(|state| state.in_flight.extend(keys.iter().cloned()))
    }

    pub(super) fn finish(&self, keys: &[String], completed: bool) -> Result<()> {
        self.update(|state| {
            for key in keys {
                state.in_flight.remove(key);
                if completed {
                    state.completed.insert(key.clone(), "success".into());
                }
            }
        })
    }

    fn update(&self, change: impl FnOnce(&mut JournalState)) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        // A later job must not publish a transition that failed to persist.
        let mut updated = state.clone();
        change(&mut updated);
        updated.save(&self.path)?;
        *state = updated;
        Ok(())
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
        state.save(path)?;
        Ok(state)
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

    fn save(&self, path: &Path) -> Result<()> {
        let temporary = path.with_extension("next");
        let mut file = File::create(&temporary).context("cannot open Push Journal staging file")?;
        file.write_all(serde_yaml::to_string(self)?.as_bytes())?;
        file.sync_all()?;
        fs::rename(temporary, path).context("cannot replace Push Journal")?;
        #[cfg(unix)]
        File::open(path.parent().expect("Push Journal has a parent"))?.sync_all()?;
        Ok(())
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
