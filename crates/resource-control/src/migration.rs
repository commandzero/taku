//! Offline, project-wide conversion of single-file Resources.
mod transaction;
pub(crate) use transaction::ACTIVE;

use crate::canonical::{parse_resource, reject_symlink_components};
use crate::{
    InventoryEntry, Project, ResourceFormat, Selection, git_root, list_inventory, load_project,
    observe,
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use transaction::Change;

#[derive(Serialize)]
pub struct MigrationReport {
    applied: bool,
    default_changed: bool,
    files: BTreeMap<PathBuf, PathBuf>,
    warnings: Vec<String>,
}

/// Plan a Project-wide TOON migration, applying it only when requested.
///
/// # Errors
///
/// Returns an error if the Project cannot be inspected, conversion would lose data,
/// a destination is occupied, or recovery or publication fails.
pub fn migrate_to_toon(path: &Path, apply: bool) -> Result<MigrationReport> {
    let root = git_root(path)?;
    reject_symlink_components(&root, &root.join(".taku/cache/project.lock"))?;
    let _lock = if apply {
        let lock = crate::project::lock_project(&root)?;
        transaction::recover(&root)?;
        Some(lock)
    } else {
        None
    };
    let mut project = load_project(&root)?;
    let mut plan = Plan::new(&root, apply);
    for environment in project.environments.keys() {
        plan.collect(environment)?;
    }
    plan.update_cache()?;
    plan.update_default(&mut project)?;
    if apply {
        transaction::apply(&root, &plan.changes)?;
    }
    Ok(plan.report)
}

struct Plan<'a> {
    root: &'a Path,
    report: MigrationReport,
    destinations: BTreeSet<PathBuf>,
    caches: BTreeSet<PathBuf>,
    changes: Vec<Change>,
}

impl<'a> Plan<'a> {
    const fn new(root: &'a Path, applied: bool) -> Self {
        Self {
            root,
            report: MigrationReport {
                applied,
                default_changed: false,
                files: BTreeMap::new(),
                warnings: vec![],
            },
            destinations: BTreeSet::new(),
            caches: BTreeSet::new(),
            changes: vec![],
        }
    }

    fn collect(&mut self, environment: &str) -> Result<()> {
        crate::scheduler::check_migration(self.root, environment)?;
        let selection = Selection {
            environment: Some(environment.into()),
            ..Default::default()
        };
        for item in list_inventory(self.root, &selection)? {
            let source = self.root.join(&item.path);
            if source.is_dir() || source.extension().is_some_and(|e| e == "toon") {
                continue;
            }
            self.convert(&item)
                .with_context(|| format!("converting {}", item.path))?;
        }
        Ok(())
    }

    fn convert(&mut self, item: &InventoryEntry) -> Result<()> {
        let path = PathBuf::from(&item.path);
        let dest = path.with_extension("toon");
        let source = self.root.join(&path);
        let target = self.root.join(&dest);
        reject_symlink_components(self.root, &target)?;
        ensure!(
            !target.try_exists()? && self.destinations.insert(dest.clone()),
            "occupied destination {}",
            dest.display()
        );
        let original = fs::read(&source)?;
        // Inventory applies identity and metadata policy. Convert the file itself.
        let bytes = crate::toon::encode(&parse_resource(&source)?)?.into_bytes();
        ensure!(original == fs::read(&source)?, "source changed");
        self.report.files.insert(path.clone(), dest.clone());
        self.changes.push(Change::new(path, dest, &original, bytes));
        self.caches.insert(observe::cache_path(
            self.root,
            &item.environment,
            &item.target,
            item.namespace.as_deref(),
            &item.resource_type,
        ));
        Ok(())
    }

    fn update_cache(&mut self) -> Result<()> {
        for cache in &self.caches {
            reject_symlink_components(self.root, cache)?;
            if !cache.try_exists()? {
                continue;
            }
            let original = fs::read(cache)?;
            let mut file = observe::load_observation(cache)?;
            let mut changed = false;
            for observation in file.resources.values_mut() {
                if let Some(dest) = self.report.files.get(Path::new(&observation.path)) {
                    observation.path = dest.display().to_string();
                    changed = true;
                }
            }
            if changed {
                let path = cache.strip_prefix(self.root)?.to_owned();
                self.changes.push(Change::new(
                    path.clone(),
                    path,
                    &original,
                    serde_yaml::to_string(&file)?.into_bytes(),
                ));
            }
        }
        Ok(())
    }

    fn update_default(&mut self, project: &mut Project) -> Result<()> {
        if !self.report.files.is_empty() {
            self.report.warnings.push(
                "Conversion drops source formatting and comments outside string values.".into(),
            );
        }
        if project.resource_format == ResourceFormat::Toon {
            return Ok(());
        }
        self.report.default_changed = true;
        let path = PathBuf::from(".taku/project.yaml");
        let original = fs::read(self.root.join(&path))?;
        ensure!(
            serde_yaml::from_slice::<Project>(&original)? == *project,
            "project changed"
        );
        project.resource_format = ResourceFormat::Toon;
        self.report
            .warnings
            .push("Rewriting project.yaml drops YAML comments and formatting.".into());
        self.changes.push(Change::new(
            path.clone(),
            path,
            &original,
            serde_yaml::to_string(project)?.into_bytes(),
        ));
        Ok(())
    }
}
