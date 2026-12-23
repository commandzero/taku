use super::{ObservedInventory, PullResult};
use crate::application::load_installed;
use crate::canonical::{InventoryEntry, Selection, list_inventory};
use crate::lifecycle::{DeletionMarker, deletion_markers};
use crate::observe::{ObservationFile, binding, save_observation};
use crate::project::load_project_at_root;
use crate::resolution::{
    ResolvedApplication, baseline_from, baseline_path, load_baseline, save_baseline,
};
use crate::{MissingPolicy, TargetBaseline, git_root};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod decisions;
mod mutations;

use decisions::{PullPolicy, ResourceOutcome, reconcile_resource};
use mutations::{ResourceMutation, apply};

pub fn pull(
    root: &Path,
    selection: &Selection,
    missing: Option<MissingPolicy>,
) -> Result<Vec<PullResult>> {
    let root = git_root(root)?;
    let _paths = crate::project::guard_resource_paths(&root)?;
    let mut view = ObservedInventory::at_root(root, selection)?;
    let mut plan = PullPlan::default();
    for item in list_inventory(&view.root, selection)? {
        plan.resource(&mut view, item, missing)?;
    }
    for (path, marker) in deletion_markers(&view.root, selection)? {
        plan.marker(&mut view, path, marker)?;
    }
    plan.finish(view)
}

// Re-read inputs once before applying the plan, not once per Resource. A
// marker-only collection needs its binding but does not require a baseline.
fn recheck(view: &ObservedInventory) -> Result<()> {
    let project = load_project_at_root(&view.root)?;
    let mut applications = BTreeMap::new();
    for name in view.applications.keys() {
        let target = project
            .environments
            .get(&view.environment)
            .and_then(|env| env.targets.get(name))
            .context("Target changed during Pull")?;
        applications.insert(name, load_installed(&view.root, &target.application)?);
        if let Some((baseline, _)) = view.resolutions.get(name) {
            let current = load_baseline(&baseline_path(&view.root, &view.environment, name))?;
            anyhow::ensure!(&current == baseline, "Target Baseline changed during Pull");
        }
    }
    for bound in view.bindings.values() {
        let current = binding(
            &view.root,
            &project,
            &view.environment,
            &bound.target,
            &applications[&bound.target],
            bound.namespace.as_deref(),
            &bound.resource_type,
        )?;
        anyhow::ensure!(
            current == bound.expected,
            "Observed State binding changed during Pull"
        );
    }
    Ok(())
}

#[derive(Default)]
struct PullPlan {
    reports: Vec<PullResult>,
    resources: Vec<ResourceMutation>,
    markers: Vec<(PathBuf, DeletionMarker)>,
    baselines: BTreeMap<PathBuf, TargetBaseline>,
    has_conflict: bool,
}

impl PullPlan {
    fn resource(
        &mut self,
        view: &mut ObservedInventory,
        item: InventoryEntry,
        missing: Option<MissingPolicy>,
    ) -> Result<()> {
        let path = view.root.join(&item.path);
        let (resource_type, observation, metadata_track) = view.resource(&item)?;
        let resource = observation
            .resources
            .get_mut(&item.id)
            .context("selected Resource is absent from Observed State")?;
        let outcome = reconcile_resource(
            &item.value,
            resource_type,
            resource,
            PullPolicy {
                missing,
                metadata_track,
            },
        )?;
        match &outcome {
            ResourceOutcome::Pull(value) => {
                self.resources
                    .push((path, Some(value.clone()), resource_type.clone()))
            }
            ResourceOutcome::Delete => self.resources.push((path, None, resource_type.clone())),
            ResourceOutcome::Conflict(_) => self.has_conflict = true,
            ResourceOutcome::Unchanged | ResourceOutcome::LocalOnly => {}
        }
        if !matches!(outcome, ResourceOutcome::Conflict(_)) {
            resource.requires_pull = false;
            let baseline = observed_baseline(observation);
            self.baselines.insert(
                baseline_path(&view.root, &view.environment, &item.target),
                baseline,
            );
        }
        self.reports.push(report(
            &view.environment,
            (item.target, item.namespace, item.resource_type, item.id),
            outcome.report(),
        ));
        Ok(())
    }

    fn marker(
        &mut self,
        view: &mut ObservedInventory,
        marker_path: PathBuf,
        mut marker: DeletionMarker,
    ) -> Result<()> {
        let (path, _) = view.prepare_collection(
            &marker.target,
            marker.namespace.as_deref(),
            &marker.resource_type,
        )?;
        let observation = view
            .observations
            .get_mut(&path)
            .context("missing prepared observation")?;
        let resource = observation
            .resources
            .get_mut(&marker.id)
            .context("selected deletion marker is absent from Observed State")?;
        let mut outcome = "unchanged";
        if let Some(guard) = &resource.guard
            && &marker.guard != guard
        {
            marker.guard.clone_from(guard);
            self.markers.push((marker_path, marker.clone()));
            outcome = "pulled";
        }
        resource.requires_pull = false;
        let baseline = observed_baseline(observation);
        self.baselines.insert(
            baseline_path(&view.root, &view.environment, &marker.target),
            baseline,
        );
        self.reports.push(report(
            &view.environment,
            (
                marker.target,
                marker.namespace,
                marker.resource_type,
                marker.id,
            ),
            outcome,
        ));
        Ok(())
    }

    fn finish(mut self, view: ObservedInventory) -> Result<Vec<PullResult>> {
        if self.has_conflict {
            for report in self
                .reports
                .iter_mut()
                .filter(|report| matches!(report.outcome.as_str(), "pulled" | "deleted"))
            {
                report.outcome = "blocked_by_conflict".into();
            }
            return Ok(self.reports);
        }
        recheck(&view)?;
        apply(&self.resources)?;
        for (path, marker) in self.markers {
            std::fs::write(path, serde_yaml::to_string(&marker)?)?;
        }
        for (path, observation) in view.observations {
            save_observation(&path, &observation)?;
        }
        for (path, baseline) in self.baselines {
            save_baseline(&path, &baseline)?;
        }
        Ok(self.reports)
    }
}

fn observed_baseline(observation: &ObservationFile) -> TargetBaseline {
    baseline_from(&ResolvedApplication {
        application_version: observation.application_version.clone(),
        catalog_version: observation.catalog_version.clone(),
        selected: observation.definitions.clone(),
        resource_types: BTreeMap::new(),
    })
}

fn report(
    environment: &str,
    (target, namespace, resource_type, id): (String, Option<String>, String, String),
    outcome: &str,
) -> PullResult {
    PullResult {
        environment: environment.to_owned(),
        target,
        namespace,
        resource_type,
        id,
        outcome: outcome.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolution::resolve_version;
    use std::fs;

    fn prepared_view() -> Result<(tempfile::TempDir, ObservedInventory, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(root)
                .status()?
                .success()
        );
        crate::initialize(root, crate::RepositoryLayout::Single, vec!["dev".into()])?;
        crate::install_applications(root, &["elasticsearch".into()])?;
        crate::add_target(
            root,
            Some("dev"),
            "elasticsearch",
            "es",
            "https://es.example",
        )?;
        let mut view = ObservedInventory::new(root, &Selection::default())?;
        let app = load_installed(root, "elasticsearch")?;
        let target = &view.project.environments["dev"].targets["es"];
        let resolved = resolve_version(&app, target, "9.1.0")?;
        let baseline = baseline_from(&resolved);
        let path = baseline_path(root, "dev", "es");
        save_baseline(&path, &baseline)?;
        view.resolutions
            .insert("es".into(), (baseline.clone(), resolved));
        let ty = "ingest_pipelines";
        let expected = binding(&view.root, &view.project, "dev", "es", &app, None, ty)?;
        let cache = crate::observe::cache_path(root, "dev", "es", None, ty);
        let observation = ObservationFile {
            schema_version: crate::SCHEMA_VERSION,
            observed_at: chrono::Utc::now(),
            binding: expected,
            application_version: baseline.application_version.clone(),
            catalog_version: baseline.catalog_version.clone(),
            definitions: baseline.definitions.clone(),
            identity_pointers: None,
            resources: BTreeMap::new(),
        };
        save_observation(&cache, &observation)?;
        view.prepare_collection("es", None, ty)?;
        recheck(&view)?;
        Ok((temp, view, cache))
    }

    #[test]
    fn pull_rechecks_project_and_installed_catalog_before_applying_resources() -> Result<()> {
        for (file, field, value) in [
            (
                ".taku/project.yaml",
                "max_requests",
                serde_yaml::Value::from(7),
            ),
            (
                ".taku/applications/elasticsearch/version-9.yaml",
                "version",
                serde_yaml::Value::from("9.9.9"),
            ),
        ] {
            let (_temp, view, cache) = prepared_view()?;
            let path = view.root.join("es/ingest_pipelines/Pipeline.json");
            fs::create_dir_all(path.parent().unwrap())?;
            let original = r#"{"id":"pipe-1","name":"Pipeline","processors":[]}"#;
            fs::write(&path, original)?;
            let ty = view.resolutions["es"].1.resource_types["ingest_pipelines"].clone();
            let mut plan = PullPlan::default();
            plan.resources.push((path.clone(), None, ty));
            let before = fs::read(&cache)?;
            let config = view.root.join(file);
            let mut document: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&config)?)?;
            document[field] = value;
            fs::write(config, serde_yaml::to_string(&document)?)?;
            let error = plan.finish(view).unwrap_err();
            assert!(
                error.to_string().contains("binding changed"),
                "{file}: {error:#}"
            );
            assert_eq!(fs::read_to_string(path)?, original);
            assert_eq!(fs::read(cache)?, before);
        }
        Ok(())
    }

    #[test]
    fn pull_rechecks_baseline_and_hint_changes_before_writing_observations() -> Result<()> {
        let (temp, mut view, cache) = prepared_view()?;
        let root = temp.path();
        let path = baseline_path(root, "dev", "es");
        let mut baseline = load_baseline(&path)?;
        baseline.application_version = "9.2.0".into();
        save_baseline(&path, &baseline)?;
        assert!(
            recheck(&view)
                .unwrap_err()
                .to_string()
                .contains("Baseline changed")
        );
        baseline.application_version = "9.1.0".into();
        save_baseline(&path, &baseline)?;
        recheck(&view)?;
        fs::create_dir_all(root.join("es"))?;
        fs::write(
            root.join("es/.target.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )?;
        let before = fs::read(&cache)?;
        view.observations
            .values_mut()
            .next()
            .unwrap()
            .catalog_version = "not-written".into();
        let error = PullPlan::default().finish(view).unwrap_err();
        assert!(error.to_string().contains("binding changed"), "{error}");
        assert_eq!(fs::read(cache)?, before);
        Ok(())
    }
}
