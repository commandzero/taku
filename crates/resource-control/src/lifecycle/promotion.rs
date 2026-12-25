use crate::application::load_installed;
use crate::canonical::{
    InventoryEntry, Selection, list_inventory, reject_symlink_components,
    resource_directory_in_namespace, resource_path, write_canonical_resource,
};
use crate::project::{current_environment, lock_project};
use crate::resolution::{ResolvedApplication, baseline_path, for_local_use, load_baseline};
use crate::{IdScope, Project, RepositoryLayout, TargetConfig, git_root, load_project};
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize)]
pub struct PromotionResult {
    pub from_environment: String,
    pub to_environment: String,
    pub from_target: String,
    pub to_target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub resource_type: Option<String>,
    pub id: String,
    pub outcome: String,
}

pub(super) fn promote(
    root: &Path,
    (from_environment, to_environment): (Option<&str>, Option<&str>),
    (from_target, to_target): (Option<&str>, Option<&str>),
) -> Result<Vec<PromotionResult>> {
    let root = git_root(root)?;
    let _lock = lock_project(&root)?;
    let project = load_project(&root)?;
    if project.layout != RepositoryLayout::Multi {
        bail!("Single-layout Promotion requires explicit source and destination Projects");
    }
    let destination = current_environment(&root, &project, to_environment)?;
    let destination_config = project.environment(&destination)?;
    let source = from_environment
        .or(destination_config.from.as_deref())
        .context("destination Environment has no upstream `from` mapping")?;
    let source_targets = &project
        .environments
        .get(source)
        .with_context(|| format!("unknown Environment {source}"))?
        .targets;
    if let Some(from) = from_target {
        require_target(source_targets, source, from)?;
    }
    let pairs = target_pairs(
        &destination_config.targets,
        &destination,
        from_target,
        to_target,
    )?;
    let mut out = Vec::new();
    for (from, to) in pairs {
        let route = PromotionRoute {
            from_environment: source,
            from_target: &from,
            to: Destination {
                root: &root,
                project: &project,
                environment: &destination,
                target: &to,
            },
        };
        route.promote_in_project(source_targets, &mut out)?;
    }
    Ok(out)
}

fn target_pairs(
    targets: &BTreeMap<String, TargetConfig>,
    environment: &str,
    from_target: Option<&str>,
    to_target: Option<&str>,
) -> Result<Vec<(String, String)>> {
    if let Some(to) = to_target {
        let target = require_target(targets, environment, to)?;
        let from = target.from.as_deref().or(from_target).unwrap_or(to);
        return Ok(vec![(from.to_owned(), to.to_owned())]);
    }
    Ok(targets
        .iter()
        .filter_map(|(to, target)| {
            let from = target.from.as_deref().unwrap_or(to);
            from_target
                .is_none_or(|filter| from == filter)
                .then(|| (from.to_owned(), to.clone()))
        })
        .collect())
}

fn require_target<'a>(
    targets: &'a BTreeMap<String, TargetConfig>,
    environment: &str,
    name: &str,
) -> Result<&'a TargetConfig> {
    targets
        .get(name)
        .with_context(|| format!("unknown Target {name} in Environment {environment}"))
}

/// Promote Resources between Targets in two Single-layout Projects.
///
/// # Errors
///
/// Returns an error if either Project or the mapping is invalid, the definitions are
/// incompatible, or copying fails.
pub fn promote_projects(
    source_root: &Path,
    destination_root: &Path,
    from_target: &str,
    to_target: &str,
) -> Result<Vec<PromotionResult>> {
    let source_root = git_root(source_root)?;
    let destination_root = git_root(destination_root)?;
    let _lock = lock_project(&destination_root)?;
    let source_project = load_project(&source_root)?;
    let destination_project = load_project(&destination_root)?;
    if (source_project.layout, destination_project.layout)
        != (RepositoryLayout::Single, RepositoryLayout::Single)
    {
        bail!("explicit cross-Project Promotion requires two Single-layout Projects");
    }
    let source_environment = source_project.single_environment()?;
    let destination_environment = destination_project.single_environment()?;
    let source = Destination {
        root: &source_root,
        project: &source_project,
        environment: &source_environment,
        target: from_target,
    };
    let route = PromotionRoute {
        from_environment: &source_environment,
        from_target,
        to: Destination {
            root: &destination_root,
            project: &destination_project,
            environment: &destination_environment,
            target: to_target,
        },
    };
    let destination_resolved = cross_project_types(&source, &route.to)?;
    let selection = Selection {
        targets: vec![from_target.into()],
        ..Default::default()
    };
    route.copy(
        list_inventory(&source_root, &selection)?,
        &destination_resolved,
    )
}

fn cross_project_types(
    source: &Destination<'_>,
    destination: &Destination<'_>,
) -> Result<ResolvedApplication> {
    let source_target = source.target_config()?;
    let destination_target = destination.target_config()?;
    if source_target.application != destination_target.application {
        bail!("Promotion Targets use incompatible Applications");
    }
    let source_app = load_installed(source.root, &source_target.application)?;
    let destination_app = load_installed(destination.root, &destination_target.application)?;
    let source_baseline = load_baseline(&baseline_path(
        source.root,
        source.environment,
        source.target,
    ))
    .ok();
    let destination_baseline = load_baseline(&baseline_path(
        destination.root,
        destination.environment,
        destination.target,
    ))
    .ok();
    let source_resolved = for_local_use(&source_app, source_target, source_baseline.as_ref())?;
    let destination_resolved = for_local_use(
        &destination_app,
        destination_target,
        destination_baseline.as_ref(),
    )?;
    if resolved_identity(&source_resolved) != resolved_identity(&destination_resolved)
        || !matching_identities(
            &source_resolved,
            &destination_resolved,
            source_resolved.resource_types.keys(),
        )
    {
        bail!("Promotion installed Applications are not exactly compatible");
    }
    Ok(destination_resolved)
}

fn matching_identities<'a>(
    source: &ResolvedApplication,
    destination: &ResolvedApplication,
    mut types: impl Iterator<Item = &'a String>,
) -> bool {
    types.all(|name| {
        source
            .resource_types
            .get(name)
            .zip(destination.resource_types.get(name))
            .is_some_and(|(source, target)| {
                source.namespaced == target.namespaced
                    && source.id.scope == target.id.scope
                    && source.id.pointer == target.id.pointer
                    && source.id.pointers == target.id.pointers
            })
    })
}

fn resolved_identity(application: &ResolvedApplication) -> (&str, &str, &BTreeMap<String, String>) {
    (
        &application.application_version,
        &application.catalog_version,
        &application.selected,
    )
}

struct Destination<'a> {
    root: &'a Path,
    project: &'a Project,
    environment: &'a str,
    target: &'a str,
}

struct PromotionRoute<'a> {
    from_environment: &'a str,
    from_target: &'a str,
    to: Destination<'a>,
}

impl PromotionRoute<'_> {
    fn promote_in_project(
        &self,
        source_targets: &BTreeMap<String, TargetConfig>,
        out: &mut Vec<PromotionResult>,
    ) -> Result<()> {
        let Some(source) = source_targets.get(self.from_target) else {
            out.push(self.result(None, "skipped_unresolved"));
            return Ok(());
        };
        let destination = self.to.target_config()?;
        if source.application != destination.application {
            bail!(
                "Promotion Targets {} and {} use incompatible Applications",
                self.from_target,
                self.to.target
            );
        }
        let application = load_installed(self.to.root, &destination.application)?;
        let baseline = load_baseline(&baseline_path(
            self.to.root,
            self.to.environment,
            self.to.target,
        ))
        .ok();
        let resolved = for_local_use(&application, destination, baseline.as_ref())?;
        let source_baseline = load_baseline(&baseline_path(
            self.to.root,
            self.from_environment,
            self.from_target,
        ))
        .ok();
        let source_resolved = for_local_use(&application, source, source_baseline.as_ref())?;
        let selection = Selection {
            environment: Some(self.from_environment.into()),
            targets: vec![self.from_target.into()],
            ..Default::default()
        };
        let items = list_inventory(self.to.root, &selection)?;
        let types = items.iter().map(|item| &item.resource_type);
        if !matching_identities(&source_resolved, &resolved, types) {
            bail!("Promotion Targets use incompatible Resource identities");
        }
        out.extend(self.copy(items, &resolved)?);
        Ok(())
    }

    fn copy(
        &self,
        items: Vec<InventoryEntry>,
        resolved: &ResolvedApplication,
    ) -> Result<Vec<PromotionResult>> {
        // Separate adoptions can assign a shared filename to different IDs.
        // Resolve the whole route by identity before replacing any files.
        let existing = self.to.existing_resources()?;
        let mut identities = BTreeSet::new();
        let mut paths = BTreeSet::new();
        let mut writes = Vec::with_capacity(items.len());
        for mut item in items {
            let key = resource_key(&item);
            if !identities.insert(key.clone()) {
                bail!("duplicate Promotion source ID {}", item.id);
            }
            let rt = resolved
                .resource_types
                .get(&item.resource_type)
                .context("Promotion Resource Type unavailable at destination")?;
            item.value = self.to.normalize(&item, rt)?;
            if existing.deletions.contains(&key) {
                bail!(
                    "Promotion destination has a Deletion Marker for {}",
                    item.id
                );
            }
            let path = self
                .to
                .destination_path(&item, rt, existing.paths.get(&key))?;
            if !paths.insert(path.as_os_str().to_ascii_lowercase()) {
                bail!("duplicate Promotion destination: {}", path.display());
            }
            writes.push((item, path, rt));
        }
        let mut results = Vec::with_capacity(writes.len());
        for (item, path, rt) in writes {
            write_canonical_resource(&path, &item.value, rt)?;
            results.push(self.result(Some(item), "promoted"));
        }
        Ok(results)
    }

    fn result(&self, item: Option<InventoryEntry>, outcome: &str) -> PromotionResult {
        let (namespace, resource_type, id) = match item {
            Some(item) => (item.namespace, Some(item.resource_type), item.id),
            None => (None, None, String::new()),
        };
        PromotionResult {
            from_environment: self.from_environment.into(),
            to_environment: self.to.environment.into(),
            from_target: self.from_target.into(),
            to_target: self.to.target.into(),
            namespace,
            resource_type,
            id,
            outcome: outcome.into(),
        }
    }
}

type ResourceKey = (Option<String>, String, String);

struct ExistingResources {
    paths: BTreeMap<ResourceKey, PathBuf>,
    deletions: BTreeSet<ResourceKey>,
}

fn resource_key(item: &InventoryEntry) -> ResourceKey {
    (
        item.namespace.clone(),
        item.resource_type.clone(),
        item.id.clone(),
    )
}

impl Destination<'_> {
    fn existing_resources(&self) -> Result<ExistingResources> {
        let selection = Selection {
            environment: Some(self.environment.into()),
            targets: vec![self.target.into()],
            ..Default::default()
        };
        let mut paths = BTreeMap::new();
        for item in list_inventory(self.root, &selection)? {
            if paths
                .insert(resource_key(&item), self.root.join(&item.path))
                .is_some()
            {
                bail!("duplicate Promotion destination ID {}", item.id);
            }
        }
        let deletions = super::deletion_markers(self.root, &selection)?
            .into_iter()
            .map(|(_, marker)| (marker.namespace, marker.resource_type, marker.id))
            .collect();
        Ok(ExistingResources { paths, deletions })
    }

    fn destination_path(
        &self,
        item: &InventoryEntry,
        rt: &crate::ResourceType,
        existing: Option<&PathBuf>,
    ) -> Result<PathBuf> {
        if item.id_scope != IdScope::Universal {
            bail!(
                "Resource {} has Target-scoped identity and cannot be promoted",
                item.id
            );
        }
        let path = match existing {
            Some(path) => path.clone(),
            None => self.new_path(item, rt)?,
        };
        if rt.filesystem.is_none() {
            self.require_free_path(&path.with_extension("taku.tmp"))?;
        }
        self.require_free_path(&path.with_extension("delete.yaml"))?;
        Ok(path)
    }

    fn require_free_path(&self, path: &Path) -> Result<()> {
        reject_symlink_components(self.root, path)?;
        if path.try_exists()? {
            bail!("Promotion destination already occupied: {}", path.display());
        }
        Ok(())
    }

    fn new_path(&self, item: &InventoryEntry, rt: &crate::ResourceType) -> Result<PathBuf> {
        let filename = Path::new(&item.path)
            .file_name()
            .and_then(|name| name.to_str())
            .context("Resource filename is not valid UTF-8")?;
        let namespace = item.namespace.as_deref();
        let directory = resource_directory_in_namespace(
            self.root,
            self.project,
            self.environment,
            self.target,
            namespace,
            &item.resource_type,
        );
        let path = resource_path(&directory, &item.value, rt, filename)?;
        self.require_free_path(&path)?;
        Ok(path)
    }

    fn target_config(&self) -> Result<&TargetConfig> {
        require_target(
            &self.project.environment(self.environment)?.targets,
            self.environment,
            self.target,
        )
    }

    fn normalize(
        &self,
        item: &InventoryEntry,
        resource_type: &crate::ResourceType,
    ) -> Result<serde_json::Value> {
        let hints = crate::hints::resolve(
            self.root,
            self.project,
            self.environment,
            self.target,
            item.namespace.as_deref(),
            &item.resource_type,
        )?;
        crate::hints::validate_tracking(resource_type, &hints, &item.resource_type)?;
        if hints.track {
            Ok(item.value.clone())
        } else {
            crate::transport::without_metadata(&item.value, resource_type)
        }
    }
}
