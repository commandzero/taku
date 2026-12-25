use crate::application::load_installed;
use crate::canonical::Selection;
use crate::project::current_environment;
use crate::provider::resolve_auth;
use crate::resolution::{
    ResolvedApplication, baseline_from, baseline_path, discover, save_baseline,
};
use crate::{git_root, load_project};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) struct Session {
    pub(crate) app: crate::ApplicationDefinition,
    pub(crate) auth: crate::provider::SecretFields,
}

pub(crate) struct RemoteDiscovery {
    pub(crate) sessions: BTreeMap<String, Session>,
    pub(crate) root: PathBuf,
    pub(crate) project: crate::Project,
    pub(crate) environment: String,
    pub(crate) resolved: BTreeMap<String, ResolvedApplication>,
    missing_baselines: Vec<(PathBuf, crate::TargetBaseline)>,
}

pub(crate) fn discover_remote(
    root: &Path,
    selection: &Selection,
    cli_provider: &BTreeMap<String, String>,
) -> Result<RemoteDiscovery> {
    let root = git_root(root)?;
    let project = load_project(&root)?;
    crate::hints::validate_project_placement(&root, &project)?;
    let environment = current_environment(&root, &project, selection.environment.as_deref())?;
    let mut sessions = BTreeMap::new();
    let mut resolved = BTreeMap::new();
    let mut missing_baselines = Vec::new();
    for (target_name, target) in &project.environment(&environment)?.targets {
        if !selection.targets.is_empty() && !selection.targets.contains(target_name) {
            continue;
        }
        let app = load_installed(&root, &target.application)?;
        crate::hints::validate_application_tree(&root, &project, &environment, target_name, &app)?;
        let auth = resolve_auth(&root, &project, &environment, target, cli_provider)?;
        let discovered = discover(&app, target, &auth)?;
        let baseline = baseline_path(&root, &environment, target_name);
        if !baseline.exists() {
            missing_baselines.push((baseline, baseline_from(&discovered)));
        }
        sessions.insert(target_name.clone(), Session { app, auth });
        resolved.insert(target_name.clone(), discovered);
    }
    Ok(RemoteDiscovery {
        sessions,
        root,
        project,
        environment,
        resolved,
        missing_baselines,
    })
}

impl RemoteDiscovery {
    pub(crate) fn session(&self, target: &str) -> Result<&Session> {
        self.sessions
            .get(target)
            .with_context(|| format!("missing session for Target {target}"))
    }

    pub(crate) fn application(&self, target: &str) -> Result<&ResolvedApplication> {
        self.resolved
            .get(target)
            .with_context(|| format!("missing discovery for Target {target}"))
    }

    pub(crate) fn persist_baselines(&self) -> Result<()> {
        for (path, baseline) in &self.missing_baselines {
            save_baseline(path, baseline)?;
        }
        Ok(())
    }
}
