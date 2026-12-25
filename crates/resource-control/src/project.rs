use crate::{
    EnvironmentConfig, InitResult, Project, RepositoryLayout, SCHEMA_VERSION, TargetConfig,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextFile {
    schema_version: u32,
    environment: String,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TargetListing {
    pub environment: String,
    pub name: String,
    pub application: String,
    pub url: String,
}

impl Project {
    pub(crate) fn environment(&self, name: &str) -> Result<&EnvironmentConfig> {
        self.environments
            .get(name)
            .with_context(|| format!("unknown Environment {name}"))
    }

    pub(crate) fn target(&self, environment: &str, name: &str) -> Result<&TargetConfig> {
        self.environment(environment)?
            .targets
            .get(name)
            .with_context(|| format!("unknown Target {name}"))
    }

    pub(crate) fn single_environment(&self) -> Result<String> {
        self.environments
            .keys()
            .next()
            .cloned()
            .context("Single layout requires exactly one Environment")
    }
}

/// Resolve the canonical root of the Git worktree containing this path.
///
/// # Errors
///
/// Returns an error if Git cannot identify the worktree or its path is invalid or
/// inaccessible.
pub fn git_root(path: &Path) -> Result<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(path)
        .output()
        .context("failed to inspect Git worktree")?;
    if !output.status.success() {
        bail!("not inside a Git worktree");
    }
    let root =
        String::from_utf8(output.stdout).context("Git returned a non-UTF-8 worktree path")?;
    fs::canonicalize(root.trim()).context("failed to resolve Git worktree root")
}

/// Create a Project at the exact Git worktree root.
///
/// # Errors
///
/// Returns an error if the path, layout, or Environment names are invalid, the Project
/// already exists, or writing metadata fails.
pub fn initialize(
    path: &Path,
    layout: RepositoryLayout,
    environment_names: Vec<String>,
) -> Result<InitResult> {
    let requested = fs::canonicalize(path).context("failed to resolve project path")?;
    let root = git_root(&requested)?;
    if requested != root {
        bail!(
            "Taku must be initialized at the exact Git worktree root: {}",
            root.display()
        );
    }
    if environment_names.is_empty() {
        bail!("at least one Environment is required");
    }
    if layout == RepositoryLayout::Single && environment_names.len() != 1 {
        bail!("Single layout requires exactly one Environment");
    }
    let taku_dir = root.join(".taku");
    let mut environments = BTreeMap::new();
    for name in &environment_names {
        if name.is_empty()
            || environments
                .insert(name.clone(), EnvironmentConfig::default())
                .is_some()
        {
            bail!("Environment names must be non-empty and unique");
        }
    }
    fs::create_dir_all(&taku_dir).context("failed to create .taku directory")?;
    let _project_lock = lock_project(&root)?;
    if taku_dir.join("project.yaml").exists() {
        bail!("Project is already initialized");
    }
    let project = Project {
        resource_format: crate::ResourceFormat::Toon,
        schema_version: SCHEMA_VERSION,
        layout,
        environments,
        application_source: None,
        push: crate::PushPolicy::default(),
        max_requests: 4,
    };
    save_project(&root, &project)?;
    fs::write(
        taku_dir.join(".gitignore"),
        "/cache/\n/context.yaml\n/journals/\n",
    )
    .context("failed to write Taku ignore rules")?;
    Ok(InitResult {
        project: root.display().to_string(),
        layout,
        environments: environment_names,
    })
}

/// Load and validate Project metadata from the enclosing worktree.
///
/// # Errors
///
/// Returns an error if the worktree or metadata cannot be read or the Project
/// configuration is invalid.
pub fn load_project(root: &Path) -> Result<Project> {
    let root = git_root(root)?;
    if root.join(crate::migration::ACTIVE).try_exists()? {
        bail!("interrupted TOON migration, run taku migrate --to toon --apply to recover");
    }
    let text = fs::read_to_string(root.join(".taku/project.yaml")).context("not a Taku Project")?;
    let project: Project = serde_yaml::from_str(&text).context("invalid Project metadata")?;
    if project.schema_version != SCHEMA_VERSION {
        bail!(
            "unsupported Project schema version {}",
            project.schema_version
        );
    }
    if project.max_requests == 0 {
        bail!("max_requests must be greater than zero");
    }
    validate_environment_graph(&project)?;
    Ok(project)
}

// Take this before reading project configuration or inventory and retain it
// through persistence. Ordinary writers can still run in parallel, while
// migration requires exclusive access before recovery and planning.
pub(crate) fn guard_resource_paths(root: &Path) -> Result<fs::File> {
    let lock = project_lock_file(root)?;
    lock.try_lock_shared()
        .context("Project is locked for an exclusive operation, retry later")?;
    Ok(lock)
}

pub(crate) fn lock_project(root: &Path) -> Result<fs::File> {
    let lock = project_lock_file(root)?;
    lock.lock().context("failed to lock Project metadata")?;
    Ok(lock)
}

fn project_lock_file(root: &Path) -> Result<fs::File> {
    let taku_dir = root.join(".taku");
    fs::metadata(&taku_dir).context("not a Taku Project")?;
    let cache = taku_dir.join("cache");
    crate::canonical::reject_symlink_components(root, &cache.join("project.lock"))?;
    fs::create_dir_all(&cache).context("failed to create Project lock directory")?;
    fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache.join("project.lock"))
        .context("failed to open Project lock")
}

fn save_project(root: &Path, project: &Project) -> Result<()> {
    let yaml = serde_yaml::to_string(project).context("failed to serialize Project")?;
    fs::write(root.join(".taku/project.yaml"), yaml).context("failed to write Project metadata")
}

pub fn current_environment(
    root: &Path,
    project: &Project,
    selected: Option<&str>,
) -> Result<String> {
    if let Some(name) = selected {
        if !project.environments.contains_key(name) {
            bail!("unknown Environment {name}");
        }
        return Ok(name.to_owned());
    }
    if project.layout == RepositoryLayout::Single {
        return project.single_environment();
    }
    let path = root.join(".taku/context.yaml");
    let value: ContextFile = serde_yaml::from_str(
        &fs::read_to_string(path)
            .context("no current Environment; select one with `taku context set <environment>`")?,
    )?;
    if value.schema_version != SCHEMA_VERSION {
        bail!(
            "unsupported Context schema version {}",
            value.schema_version
        );
    }
    let name = value.environment;
    if !project.environments.contains_key(&name) {
        bail!("Context selects unknown Environment {name}");
    }
    Ok(name)
}

/// Set the current Environment for this Project.
///
/// # Errors
///
/// Returns an error if the Project cannot be loaded, the Environment is unknown, or the
/// context cannot be saved.
pub fn save_context(root: &Path, environment: &str) -> Result<String> {
    let project = load_project(root)?;
    if !project.environments.contains_key(environment) {
        bail!("unknown Environment {environment}");
    }
    fs::write(
        root.join(".taku/context.yaml"),
        format!("schema_version: 1\nenvironment: {environment}\n"),
    )?;
    Ok(environment.to_owned())
}

/// List Targets in the selected or current Environment.
///
/// # Errors
///
/// Returns an error if the Project cannot be loaded or the Environment cannot be
/// resolved.
pub fn list_targets(root: &Path, environment: Option<&str>) -> Result<Vec<TargetListing>> {
    let root = git_root(root)?;
    let project = load_project(&root)?;
    let environment = current_environment(&root, &project, environment)?;
    let targets = &project.environment(&environment)?.targets;
    Ok(targets
        .iter()
        .map(|(name, target)| TargetListing {
            environment: environment.clone(),
            name: name.clone(),
            application: target.application.clone(),
            url: target.url.clone(),
        })
        .collect())
}

/// Register a Target for an installed Application.
///
/// # Errors
///
/// Returns an error if the Environment or Application is unavailable, the name is taken,
/// or the Project cannot be updated.
pub fn add_target(
    root: &Path,
    environment: Option<&str>,
    application: &str,
    name: &str,
    url: &str,
) -> Result<TargetConfig> {
    let root = git_root(root)?;
    let _project_lock = lock_project(&root)?;
    let mut project = load_project(&root)?;
    let env_name = current_environment(&root, &project, environment)?;
    if !root
        .join(".taku/applications")
        .join(application)
        .join("application.yaml")
        .is_file()
    {
        bail!("Application {application} is not installed");
    }
    let env = project
        .environments
        .get_mut(&env_name)
        .with_context(|| format!("unknown Environment {env_name}"))?;
    if env.targets.contains_key(name) {
        bail!("Target {name} already exists in Environment {env_name}");
    }
    let target = TargetConfig {
        application: application.into(),
        url: url.trim_end_matches('/').into(),
        from: None,
        auth: None,
        headers: BTreeMap::new(),
        sensitive_fields: BTreeMap::new(),
    };
    env.targets.insert(name.into(), target.clone());
    save_project(&root, &project)?;
    Ok(target)
}

/// Rename a Target and its local Resource tree.
///
/// # Errors
///
/// Returns an error if the source is unknown, the destination is taken, or updating the
/// Project or its files fails.
pub fn rename_target(root: &Path, environment: Option<&str>, old: &str, new: &str) -> Result<()> {
    let root = git_root(root)?;
    let _project_lock = lock_project(&root)?;
    let mut project = load_project(&root)?;
    let env_name = current_environment(&root, &project, environment)?;
    let env = project
        .environments
        .get_mut(&env_name)
        .with_context(|| format!("unknown Environment {env_name}"))?;
    if env.targets.contains_key(new) {
        bail!("Target {new} already exists in Environment {env_name}");
    }
    let target = env
        .targets
        .remove(old)
        .with_context(|| format!("unknown Target {old}"))?;
    env.targets.insert(new.into(), target);
    let prefix = if project.layout == RepositoryLayout::Multi {
        root.join(&env_name)
    } else {
        root.clone()
    };
    let old_path = prefix.join(old);
    if old_path.exists() {
        fs::rename(&old_path, prefix.join(new)).context("failed to rename Target Resource tree")?;
    }
    for disposable in [
        root.join(".taku/cache").join(&env_name).join(old),
        root.join(".taku/journals").join(&env_name).join(old),
        root.join(".taku/baselines")
            .join(&env_name)
            .join(format!("{old}.yaml")),
        root.join(".taku/journals")
            .join(&env_name)
            .join("push.yaml"),
    ] {
        if disposable.exists() {
            if disposable.is_dir() {
                fs::remove_dir_all(disposable)?;
            } else {
                fs::remove_file(disposable)?;
            }
        }
    }
    save_project(&root, &project)
}

fn validate_environment_graph(project: &Project) -> Result<()> {
    for start in project.environments.keys() {
        let mut seen = std::collections::BTreeSet::new();
        let mut next = Some(start.as_str());
        while let Some(name) = next {
            if !seen.insert(name.to_owned()) {
                bail!("Environment promotion mapping contains a cycle at {name}");
            }
            next = project
                .environments
                .get(name)
                .and_then(|e| e.from.as_deref());
            if let Some(parent) = next
                && !project.environments.contains_key(parent)
            {
                bail!("Environment {name} maps from unknown Environment {parent}");
            }
        }
    }
    Ok(())
}
