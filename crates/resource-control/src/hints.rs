use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const TARGET_HINT_NAME: &str = ".target.yaml";
pub(crate) const RESOURCE_HINT_NAME: &str = ".resource.yaml";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TargetHints {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<MetadataTrackingHint>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceHints {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<MetadataTrackingHint>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct MetadataTrackingHint {
    pub track: bool,
}

#[derive(Clone, Copy)]
enum HintKind {
    Target,
    ResourceType,
}

#[derive(Clone, Debug)]
pub(crate) struct HintResolution {
    pub track: bool,
    pub target_path: PathBuf,
    pub resource_path: PathBuf,
    pub target_bytes: Option<Vec<u8>>,
    pub resource_bytes: Option<Vec<u8>>,
}

impl HintResolution {
    pub(crate) fn binding_material(&self, root: &Path) -> Result<Vec<u8>> {
        let mut material = Vec::new();
        for (path, bytes) in [
            (&self.target_path, &self.target_bytes),
            (&self.resource_path, &self.resource_bytes),
        ] {
            let relative = path
                .strip_prefix(root)
                .context("hint path escapes Project")?;
            let encoded = relative.to_string_lossy();
            material.extend_from_slice(&u64::try_from(encoded.len())?.to_be_bytes());
            material.extend_from_slice(encoded.as_bytes());
            match bytes {
                Some(bytes) => {
                    material.push(1);
                    material.extend_from_slice(&u64::try_from(bytes.len())?.to_be_bytes());
                    material.extend_from_slice(bytes);
                }
                None => material.push(0),
            }
        }
        Ok(material)
    }
}

fn validate_version(version: u32, kind: &str) -> Result<()> {
    if version != crate::SCHEMA_VERSION {
        bail!("unsupported {kind} hint schema version {version}");
    }
    Ok(())
}

pub(crate) fn parse_target_hints(bytes: &[u8]) -> Result<TargetHints> {
    let hints: TargetHints = serde_yaml::from_slice(bytes).context("invalid .target.yaml")?;
    validate_version(hints.schema_version, "Target")?;
    Ok(hints)
}

pub(crate) fn parse_resource_hints(bytes: &[u8]) -> Result<ResourceHints> {
    let hints: ResourceHints = serde_yaml::from_slice(bytes).context("invalid .resource.yaml")?;
    validate_version(hints.schema_version, "Resource Type")?;
    Ok(hints)
}

fn read_hint(root: &Path, path: &Path, kind: HintKind) -> Result<Option<(Vec<u8>, Option<bool>)>> {
    crate::canonical::reject_symlink_components(root, path)?;
    if !path.exists() {
        return Ok(None);
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        let label = match kind {
            HintKind::Target => "Target",
            HintKind::ResourceType => "Resource Type",
        };
        bail!("{label} hint is not a regular file: {}", path.display());
    }
    let bytes = fs::read(path)?;
    let track = match kind {
        HintKind::Target => parse_target_hints(&bytes)?
            .metadata
            .map(|value| value.track),
        HintKind::ResourceType => parse_resource_hints(&bytes)?
            .metadata
            .map(|value| value.track),
    };
    Ok(Some((bytes, track)))
}

pub(crate) fn resolve(
    root: &Path,
    project: &crate::Project,
    environment: &str,
    target: &str,
    namespace: Option<&str>,
    resource_type: &str,
) -> Result<HintResolution> {
    let target_path =
        crate::canonical::target_root(root, project, environment, target).join(TARGET_HINT_NAME);
    let resource_path = crate::canonical::resource_directory_in_namespace(
        root,
        project,
        environment,
        target,
        namespace,
        resource_type,
    )
    .join(RESOURCE_HINT_NAME);
    let target_hint = read_hint(root, &target_path, HintKind::Target)?;
    let resource_hint = read_hint(root, &resource_path, HintKind::ResourceType)?;
    let track = resource_hint
        .as_ref()
        .and_then(|(_, track)| *track)
        .or_else(|| target_hint.as_ref().and_then(|(_, track)| *track))
        .unwrap_or(false);
    Ok(HintResolution {
        track,
        target_path,
        resource_path,
        target_bytes: target_hint.map(|(bytes, _)| bytes),
        resource_bytes: resource_hint.map(|(bytes, _)| bytes),
    })
}

pub(crate) fn validate_target_tree(
    root: &Path,
    project: &crate::Project,
    environment: &str,
    target: &str,
    resource_types: &std::collections::BTreeMap<String, crate::ResourceType>,
) -> Result<()> {
    if let Some(target_sensitive_fields) = project
        .environments
        .get(environment)
        .and_then(|config| config.targets.get(target))
        .into_iter()
        .flat_map(|target| target.sensitive_fields.values())
        .flat_map(|fields| fields.iter())
        .find(|pointer| {
            crate::model::json_pointers_overlap(pointer, crate::canonical::TAKU_NAMESPACE_POINTER)
        })
    {
        bail!("Target Sensitive Field {target_sensitive_fields} uses Taku's reserved namespace");
    }
    let target_root = crate::canonical::target_root(root, project, environment, target);
    if !target_root.exists() {
        return Ok(());
    }
    crate::canonical::reject_symlink_components(root, &target_root)?;
    validate_tree_entries(root, &target_root, &target_root, resource_types)
}

fn common_definition<'a>(
    application: &'a crate::ApplicationDefinition,
    name: &str,
) -> Option<&'a crate::ResourceType> {
    let mut definitions = application.catalogs.values().map(|catalog| {
        let definitions = catalog.resource_types.get(name)?;
        if definitions.len() != 1 {
            return None;
        }
        let definition = definitions.first()?;
        if definition
            .version
            .as_deref()
            .is_some_and(|constraint| constraint != catalog.application.version)
        {
            return None;
        }
        Some(definition)
    });
    let first = definitions.next().flatten()?;
    if !definitions.all(|definition| {
        definition.is_some_and(|definition| definition.namespaced == first.namespaced)
    }) {
        return None;
    }
    Some(first)
}

pub(crate) fn validate_application_tree(
    root: &Path,
    project: &crate::Project,
    environment: &str,
    target: &str,
    application: &crate::ApplicationDefinition,
) -> Result<()> {
    let target_config = project.target(environment, target)?;
    let baseline_path = crate::resolution::baseline_path(root, environment, target);
    if baseline_path.is_file() {
        let baseline = crate::resolution::load_baseline(&baseline_path)?;
        let resolved = crate::resolution::from_baseline(application, target_config, &baseline)?;
        validate_target_tree(root, project, environment, target, &resolved.resource_types)?;
        return validate_resolved_tracking(
            root,
            project,
            environment,
            target,
            &resolved.resource_types,
        );
    }
    let mut candidates = std::collections::BTreeMap::new();
    let Some(first_catalog) = application.catalogs.values().next() else {
        bail!("Application has no Major Version Catalogs");
    };
    for name in first_catalog.resource_types.keys() {
        let Some(first) = common_definition(application, name) else {
            continue;
        };
        let mut candidate = first.clone();
        if let Some(additions) = target_config.sensitive_fields.get(name) {
            candidate.sensitive_fields.extend(additions.iter().cloned());
        }
        candidates.insert(name.clone(), candidate);
    }
    validate_target_tree(root, project, environment, target, &candidates)?;
    validate_resolved_tracking(root, project, environment, target, &candidates)
}

pub(crate) fn validate_project_placement(root: &Path, project: &crate::Project) -> Result<()> {
    let target_roots = project
        .environments
        .iter()
        .flat_map(|(environment, config)| {
            config.targets.keys().map(move |target| {
                crate::canonical::target_root(root, project, environment, target)
            })
        })
        .collect::<HashSet<_>>();
    check_unknown_hints(root, root, &target_roots)
}

fn check_unknown_hints(
    root: &Path,
    directory: &Path,
    target_roots: &HashSet<PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if directory == root && matches!(name.as_ref(), ".git" | ".taku") {
            continue;
        }
        // Every descendant of a configured Target already has an owner. The
        // selected Target's own validator checks hint locations and symlinks.
        if target_roots.contains(&path) {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        if name == TARGET_HINT_NAME || name == RESOURCE_HINT_NAME {
            bail!(
                "reserved hint belongs to an unknown Environment or Target: {}",
                path.display()
            );
        } else if metadata.is_dir() && !metadata.file_type().is_symlink() {
            check_unknown_hints(root, &path, target_roots)?;
        }
    }
    Ok(())
}

pub(crate) fn validate_tracking(
    resource_type: &crate::ResourceType,
    hints: &HintResolution,
    type_name: &str,
) -> Result<()> {
    if !hints.track {
        return Ok(());
    }
    let Some(metadata) = &resource_type.metadata else {
        return Ok(());
    };
    for pointer in &metadata.fields {
        if resource_type
            .sensitive_fields
            .iter()
            .any(|sensitive| crate::model::json_pointers_overlap(pointer, sensitive))
        {
            bail!(
                "tracked metadata field {pointer} overlaps a Target Sensitive Field for Resource Type {type_name}"
            );
        }
    }
    Ok(())
}

pub(crate) fn validate_resolved_tracking(
    root: &Path,
    project: &crate::Project,
    environment: &str,
    target: &str,
    resource_types: &std::collections::BTreeMap<String, crate::ResourceType>,
) -> Result<()> {
    for (type_name, resource_type) in resource_types {
        if resource_type.namespaced {
            for (namespace, _) in crate::canonical::resource_directories(
                root,
                project,
                environment,
                target,
                type_name,
                true,
            )? {
                let hints = resolve(
                    root,
                    project,
                    environment,
                    target,
                    namespace.as_deref(),
                    type_name,
                )?;
                validate_tracking(resource_type, &hints, type_name)?;
            }
        } else {
            let hints = resolve(root, project, environment, target, None, type_name)?;
            validate_tracking(resource_type, &hints, type_name)?;
        }
    }
    Ok(())
}

fn hint_location(
    relative: &Path,
    types: &std::collections::BTreeMap<String, crate::ResourceType>,
) -> Result<HintKind> {
    let parts = relative
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>();
    let (name, namespaced) = match parts.as_slice() {
        [hint] if hint == TARGET_HINT_NAME => return Ok(HintKind::Target),
        [name, hint] if hint == RESOURCE_HINT_NAME => (name, false),
        [_, name, hint] if hint == RESOURCE_HINT_NAME => (name, true),
        _ => bail!(
            "reserved hint has invalid placement: {}",
            relative.display()
        ),
    };
    let Some(ty) = types.get(name.as_ref()) else {
        bail!("Resource Type {name} is unavailable but has a Directory Hint");
    };
    if ty.namespaced != namespaced {
        bail!(
            "reserved hint has invalid placement: {}",
            relative.display()
        );
    }
    Ok(HintKind::ResourceType)
}

fn validate_tree_entries(
    root: &Path,
    target_root: &Path,
    directory: &Path,
    resource_types: &std::collections::BTreeMap<String, crate::ResourceType>,
) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.file_type().is_symlink() {
            bail!("symlinked managed input is not allowed: {}", path.display());
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name == TARGET_HINT_NAME || name == RESOURCE_HINT_NAME {
            anyhow::ensure!(
                metadata.is_file(),
                "hint is not a regular file: {}",
                path.display()
            );
            let kind = hint_location(path.strip_prefix(target_root)?, resource_types)?;
            read_hint(root, &path, kind)?;
        } else if metadata.is_dir() {
            validate_tree_entries(root, target_root, &path, resource_types)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        parse_resource_hints, parse_target_hints, resolve, validate_project_placement,
        validate_target_tree,
    };
    use crate::{EnvironmentConfig, Project, RepositoryLayout};
    use std::collections::BTreeMap;

    #[test]
    fn closed_versioned_hints_parse_true_false_and_round_trip() {
        let target = parse_target_hints(b"schema_version: 1\nmetadata:\n  track: true\n").unwrap();
        assert!(target.metadata.unwrap().track);

        let resource =
            parse_resource_hints(b"schema_version: 1\nmetadata:\n  track: false\n").unwrap();
        assert!(!resource.metadata.as_ref().unwrap().track);
        let yaml = serde_yaml::to_string(&resource).unwrap();
        assert_eq!(parse_resource_hints(yaml.as_bytes()).unwrap(), resource);
    }

    #[test]
    fn closed_versioned_hints_reject_invalid_input() {
        for yaml in [
            "schema_version: 2\nmetadata:\n  track: true\n",
            "schema_version: 1\nmetadata:\n  track: sometimes\n",
            "schema_version: 1\nmetadata:\n  track: true\n  extra: false\n",
            "schema_version: 1\napplication: example\n",
        ] {
            assert!(parse_target_hints(yaml.as_bytes()).is_err(), "{yaml}");
            assert!(parse_resource_hints(yaml.as_bytes()).is_err(), "{yaml}");
        }
    }

    fn project(layout: RepositoryLayout) -> Project {
        Project {
            resource_format: crate::ResourceFormat::default(),
            schema_version: 1,
            layout,
            environments: BTreeMap::from([("dev".into(), EnvironmentConfig::default())]),
            application_source: None,
            push: crate::PushPolicy::default(),
            max_requests: 4,
        }
    }

    #[test]
    fn namespaced_tracking_validation_uses_each_directory_override() {
        for layout in [RepositoryLayout::Single, RepositoryLayout::Multi] {
            let root = tempfile::tempdir().unwrap();
            let project = project(layout);
            let target_root = crate::canonical::target_root(root.path(), &project, "dev", "api");
            let directory = target_root.join("space-a/widgets");
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(
                target_root.join(".target.yaml"),
                "schema_version: 1\nmetadata: { track: true }\n",
            )
            .unwrap();
            std::fs::write(
                directory.join(".resource.yaml"),
                "schema_version: 1\nmetadata: { track: false }\n",
            )
            .unwrap();
            // Resolved definitions include Target-added Sensitive Fields.
            let resource_type: crate::ResourceType = serde_yaml::from_str(
                "id: { pointer: /id, scope: universal }\ndisplay_name: { strategy: id }\nnamespaced: true\nmetadata: { fields: [/created_at] }\nsensitive_fields: [/created_at]\noperations: {}\n",
            )
            .unwrap();
            let definitions = BTreeMap::from([("widgets".into(), resource_type)]);
            super::validate_resolved_tracking(root.path(), &project, "dev", "api", &definitions)
                .unwrap();

            // A sibling without an override must still reject the inherited opt-in.
            std::fs::create_dir_all(target_root.join("space-b/widgets")).unwrap();
            let error = super::validate_resolved_tracking(
                root.path(),
                &project,
                "dev",
                "api",
                &definitions,
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("tracked metadata field /created_at")
            );
        }
    }

    #[test]
    fn closest_physical_directory_hint_wins() {
        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Single);
        std::fs::create_dir_all(root.path().join("api/space-a/widgets")).unwrap();
        std::fs::create_dir_all(root.path().join("api/space-b/widgets")).unwrap();
        std::fs::write(
            root.path().join("api/.target.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("api/space-a/widgets/.resource.yaml"),
            "schema_version: 1\nmetadata: { track: false }\n",
        )
        .unwrap();

        assert!(
            !resolve(
                root.path(),
                &project,
                "dev",
                "api",
                Some("space-a"),
                "widgets"
            )
            .unwrap()
            .track
        );
        assert!(
            resolve(
                root.path(),
                &project,
                "dev",
                "api",
                Some("space-b"),
                "widgets"
            )
            .unwrap()
            .track
        );
        assert!(
            !resolve(root.path(), &project, "dev", "other", None, "widgets")
                .unwrap()
                .track
        );
    }

    #[test]
    fn multi_layout_uses_environment_target_root() {
        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Multi);
        std::fs::create_dir_all(root.path().join("dev/api/widgets")).unwrap();
        std::fs::write(
            root.path().join("dev/api/.target.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();

        let resolved = resolve(root.path(), &project, "dev", "api", None, "widgets").unwrap();
        assert!(resolved.track);
        assert_eq!(
            resolved.target_path,
            root.path().join("dev/api/.target.yaml")
        );
        assert_eq!(
            resolved.resource_path,
            root.path().join("dev/api/widgets/.resource.yaml")
        );
    }

    #[test]
    fn reserved_hints_are_rejected_outside_their_exact_scope() {
        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Single);
        let resource_type: crate::ResourceType = serde_yaml::from_str(
            r"
id: { pointer: /id, scope: universal }
display_name: { strategy: id }
filesystem:
  split: frontmatter_markdown
  merge: frontmatter_markdown
  frontmatter_markdown:
    document: document.md
    body_pointer: /body
    referenced_files:
      pointer: /files
      path_pointer: /path
      name_pointer: /name
      content_pointer: /content
      extension: txt
operations: {}
",
        )
        .unwrap();
        let definitions = BTreeMap::from([("widgets".into(), resource_type)]);
        std::fs::create_dir_all(root.path().join("api/widgets/one")).unwrap();
        std::fs::write(
            root.path().join("api/widgets/one/.resource.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();

        assert!(validate_target_tree(root.path(), &project, "dev", "api", &definitions).is_err());
    }

    #[test]
    fn hint_for_an_unavailable_resource_type_is_recognized_as_invalid() {
        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Single);
        std::fs::create_dir_all(root.path().join("api/unknown")).unwrap();
        std::fs::write(
            root.path().join("api/unknown/.resource.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();

        assert!(
            validate_target_tree(root.path(), &project, "dev", "api", &BTreeMap::new()).is_err()
        );
    }

    fn project_with_api(layout: RepositoryLayout) -> Project {
        let mut project = project(layout);
        project.environments.get_mut("dev").unwrap().targets.insert(
            "api".into(),
            crate::TargetConfig {
                application: "example".into(),
                url: "http://example.test".into(),
                from: None,
                auth: None,
                headers: BTreeMap::new(),
                sensitive_fields: BTreeMap::new(),
            },
        );
        project
    }

    #[test]
    fn project_walk_stops_at_exact_target_roots_in_both_layouts() {
        for layout in [RepositoryLayout::Single, RepositoryLayout::Multi] {
            let root = tempfile::tempdir().unwrap();
            let project = project_with_api(layout);
            let api = crate::canonical::target_root(root.path(), &project, "dev", "api");
            let nested = api.join("space/widgets/projected");
            std::fs::create_dir_all(&nested).unwrap();
            std::fs::write(nested.join(".resource.yaml"), "").unwrap();
            validate_project_placement(root.path(), &project).unwrap();
            let error = validate_target_tree(root.path(), &project, "dev", "api", &BTreeMap::new())
                .unwrap_err();
            assert!(error.to_string().contains("invalid placement"));

            let unknown = api.with_file_name("api-copy").join("deep/widgets");
            std::fs::create_dir_all(&unknown).unwrap();
            std::fs::write(unknown.join(".resource.yaml"), "").unwrap();
            let error = validate_project_placement(root.path(), &project).unwrap_err();
            assert!(error.to_string().contains("api-copy"));
        }
    }

    #[test]
    fn hint_beneath_an_unknown_target_is_invalid() {
        let root = tempfile::tempdir().unwrap();
        let project = project_with_api(RepositoryLayout::Single);
        std::fs::create_dir_all(root.path().join("typo/widgets")).unwrap();
        std::fs::write(
            root.path().join("typo/widgets/.resource.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();

        assert!(validate_project_placement(root.path(), &project).is_err());
    }

    #[test]
    fn binding_material_distinguishes_absence_presence_and_raw_bytes() {
        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Single);
        std::fs::create_dir_all(root.path().join("api/widgets")).unwrap();
        let absent = resolve(root.path(), &project, "dev", "api", None, "widgets")
            .unwrap()
            .binding_material(root.path())
            .unwrap();
        std::fs::write(
            root.path().join("api/.target.yaml"),
            "schema_version: 1\nmetadata: { track: false }\n",
        )
        .unwrap();
        let present = resolve(root.path(), &project, "dev", "api", None, "widgets")
            .unwrap()
            .binding_material(root.path())
            .unwrap();
        std::fs::write(
            root.path().join("api/.target.yaml"),
            "schema_version: 1\nmetadata:\n  track: false\n",
        )
        .unwrap();
        let reformatted = resolve(root.path(), &project, "dev", "api", None, "widgets")
            .unwrap()
            .binding_material(root.path())
            .unwrap();

        assert_ne!(absent, present);
        assert_ne!(present, reformatted);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_hint_is_rejected() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let project = project(RepositoryLayout::Single);
        std::fs::create_dir_all(root.path().join("api/widgets")).unwrap();
        std::fs::write(
            root.path().join("real.yaml"),
            "schema_version: 1\nmetadata: { track: true }\n",
        )
        .unwrap();
        symlink(
            root.path().join("real.yaml"),
            root.path().join("api/widgets/.resource.yaml"),
        )
        .unwrap();

        assert!(resolve(root.path(), &project, "dev", "api", None, "widgets").is_err());
    }
}
