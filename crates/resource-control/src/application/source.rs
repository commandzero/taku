use super::ApplicationCandidate;
use super::RefreshResult;
use super::bundle::{ApplicationBundle, embedded_application, read_bundle_directory};
use crate::project::lock_project;
use crate::{ApplicationSourceConfig, Project, SCHEMA_VERSION, git_root, load_project};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::{NamedTempFile, TempDir};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SourceMetadata {
    schema_version: u32,
    location: String,
    revision: String,
}

/// Refresh the cached Application source.
///
/// # Errors
///
/// Returns an error if the source cannot be cloned, validated, or published to the
/// Project cache.
pub fn refresh_source(root: &Path, from: Option<&str>) -> Result<RefreshResult> {
    let root = git_root(root)?;
    let (_lock, result) = refresh_and_lock(&root, from)?;
    Ok(result)
}

// Explicit Install and Update hold the returned lock while consuming the shared cache.
pub(super) fn refresh_and_lock(
    root: &Path,
    from: Option<&str>,
) -> Result<(fs::File, RefreshResult)> {
    let project_path = root.join(".taku/project.yaml");
    fs::metadata(&project_path).context("not a Taku Project")?;
    let cache_parent = root.join(".taku/cache");
    fs::create_dir_all(&cache_parent)?;
    // Serialize refreshes before cloning. Cache readers use a separate publication lock.
    let _refresh_lock = lock_source_writes(&cache_parent.join("application-source.refresh.lock"))?;
    let project = {
        let _project_lock = lock_project(root)?;
        load_project(root)?
    };
    let location = from
        .map(str::to_owned)
        .or_else(|| project.application_source.map(|source| source.location))
        .context("no Git Application Source is configured")?;
    let staging = tempfile::Builder::new()
        .prefix("application-source.next-")
        .tempdir_in(&cache_parent)?;
    let result = prepare_source(location, staging.path())?;

    let lock = lock_source_writes(&source_lock_path(root))?;
    // Project writers take only the Project lock. Refresh takes it after the source lock.
    let _project_lock = lock_project(root)?;
    let current = load_project(root)?;

    // A manual Project edit can change the source while Git is cloning.
    if from.is_none()
        && current
            .application_source
            .as_ref()
            .is_none_or(|source| source.location != result.source)
    {
        bail!("configured Git Application Source changed during Refresh; retry");
    }
    let persist_source = || -> Result<()> {
        if from.is_some() {
            stage_source_config(&project_path, current, &result.source)?
                .persist(&project_path)
                .context("failed to write Project metadata")?;
        }
        Ok(())
    };
    publish_source(staging, &cache_root(root), persist_source)?;
    Ok((lock, result))
}

fn lock_source_writes(path: &Path) -> Result<fs::File> {
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.lock().with_context(|| {
        format!(
            "failed to acquire Application Source lock {}",
            path.display()
        )
    })?;
    Ok(lock)
}

fn source_lock_path(root: &Path) -> PathBuf {
    root.join(".taku/cache/application-source.lock")
}

pub(super) fn read_source_cache<T>(root: &Path, read: impl Fn() -> Result<T>) -> Result<T> {
    if let Some(_lock) = lock_existing_cache(root)? {
        return read();
    }
    // Caches created by older versions have no lock file. A refresh creates it before
    // publishing, so retry under the lock if it appeared during the first read.
    let result = read();
    if let Some(_lock) = lock_existing_cache(root)? {
        return read();
    }
    result
}

fn lock_existing_cache(root: &Path) -> Result<Option<fs::File>> {
    match fs::File::open(source_lock_path(root)) {
        Ok(lock) => {
            lock.lock_shared()
                .context("failed to lock Application Source Cache for reading")?;
            Ok(Some(lock))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("failed to open Application Source Cache lock"),
    }
}

fn prepare_source(location: String, staging: &Path) -> Result<RefreshResult> {
    let candidate = staging.join("source");
    let output = Command::new("git")
        .args(["clone", "--quiet", "--depth", "1", "--", &location])
        .arg(&candidate)
        .output()
        .context("failed to run Git for Application Source")?;
    if !output.status.success() {
        bail!("failed to refresh Git Application Source");
    }
    let revision_output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&candidate)
        .output()?;
    if !revision_output.status.success() {
        bail!("refreshed Application Source has no resolved revision");
    }
    let revision = String::from_utf8_lossy(&revision_output.stdout)
        .trim()
        .to_owned();
    let applications = validate_source_tree(&candidate)?;
    let metadata = staging.join(".source.yaml");
    fs::write(
        &metadata,
        serde_yaml::to_string(&SourceMetadata {
            schema_version: SCHEMA_VERSION,
            location: location.clone(),
            revision: revision.clone(),
        })?,
    )?;
    fs::rename(metadata, candidate.join(".source.yaml"))?;
    Ok(RefreshResult {
        source: location,
        revision,
        applications,
    })
}

fn stage_source_config(path: &Path, mut project: Project, location: &str) -> Result<NamedTempFile> {
    project.application_source = Some(ApplicationSourceConfig {
        location: location.to_owned(),
    });
    let mut staged = tempfile::Builder::new()
        .permissions(fs::metadata(path)?.permissions())
        .tempfile_in(
            path.parent()
                .context("Project metadata has no parent directory")?,
        )?;
    serde_yaml::to_writer(staged.as_file_mut(), &project)
        .context("failed to stage Project metadata")?;
    Ok(staged)
}

fn publish_source(
    staging: TempDir,
    cache: &Path,
    persist_source: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let previous = staging.path().join("previous");
    if cache.try_exists()? {
        fs::rename(cache, &previous).context("failed to back up Application Source Cache")?;
    }
    let candidate = staging.path().join("source");
    let promotion =
        fs::rename(&candidate, cache).context("failed to replace Application Source Cache");
    let cache_replaced = promotion.is_ok();
    let published = promotion.and_then(|()| persist_source());
    if let Err(error) = published {
        if let Err(rollback) = restore_cache(cache, &candidate, &previous, cache_replaced) {
            let recovery = staging.keep();
            return Err(error.context(format!(
                "Application Source Cache rollback failed: {rollback}. Refresh files retained at {}",
                recovery.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}

fn restore_cache(
    cache: &Path,
    candidate: &Path,
    previous: &Path,
    cache_replaced: bool,
) -> Result<()> {
    if cache_replaced {
        fs::rename(cache, candidate)?;
    }
    if previous.try_exists()? {
        fs::rename(previous, cache)?;
    }
    Ok(())
}

pub(super) fn load_application_from_git_source(
    root: &Path,
    location: &str,
    name: &str,
) -> Result<Option<ApplicationCandidate>> {
    let suffix: String = hex::encode(Sha256::digest(format!("{location}\0{name}").as_bytes()))
        .chars()
        .take(12)
        .collect();
    let temporary = root.join(".taku/cache").join(format!(
        "application-update.next-{}-{suffix}",
        std::process::id()
    ));
    if temporary.exists() {
        fs::remove_dir_all(&temporary)?;
    }
    let loaded = (|| -> Result<Option<ApplicationCandidate>> {
        let output = Command::new("git")
            .args(["clone", "--quiet", "--depth", "1", "--", location])
            .arg(&temporary)
            .output()
            .context("failed to run Git for installed Application source")?;
        if !output.status.success() {
            bail!("failed to refresh installed Application source");
        }
        let applications = validate_source_tree(&temporary)?;
        if !applications.iter().any(|application| application == name) {
            return Ok(None);
        }
        let revision_output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&temporary)
            .output()?;
        if !revision_output.status.success() {
            bail!("installed Application source has no resolved revision");
        }
        let revision = String::from_utf8_lossy(&revision_output.stdout)
            .trim()
            .to_owned();
        let bundle = read_bundle_directory(name, &temporary.join("applications").join(name))?;
        Ok(Some((
            bundle,
            "git".into(),
            Some(location.into()),
            Some(revision),
        )))
    })();
    let _ = fs::remove_dir_all(&temporary);
    loaded
}

pub(super) fn cache_root(root: &Path) -> std::path::PathBuf {
    root.join(".taku/cache/application-source")
}
pub(super) fn load_cached(root: &Path, name: &str) -> Result<ApplicationBundle> {
    read_bundle_directory(name, &cache_root(root).join("applications").join(name))
}
pub(super) fn source_metadata(root: &Path) -> Result<(String, String)> {
    let value: SourceMetadata =
        serde_yaml::from_str(&fs::read_to_string(cache_root(root).join(".source.yaml"))?)?;
    if value.schema_version != SCHEMA_VERSION {
        bail!(
            "unsupported Application Source metadata schema version {}",
            value.schema_version
        );
    }
    Ok((value.location, value.revision))
}
pub(super) fn source_candidate(root: &Path, name: &str) -> Result<ApplicationCandidate> {
    let cached_path = cache_root(root)
        .join("applications")
        .join(name)
        .join("application.yaml");
    if cached_path.exists() {
        let bundle = load_cached(root, name)?;
        let (location, revision) = source_metadata(root)?;
        return Ok((bundle, "git".into(), Some(location), Some(revision)));
    }
    let bundle = embedded_application(name)?;
    Ok((bundle, "embedded".into(), None, None))
}
fn validate_source_tree(root: &Path) -> Result<Vec<String>> {
    let applications = root.join("applications");
    let mut names = Vec::new();
    for entry in
        fs::read_dir(&applications).context("Application Source has no applications directory")?
    {
        let entry = entry?;
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            bail!("Application Source contains a symlink or special entry");
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let definition_path = entry.path().join("application.yaml");
        let definition_metadata = fs::symlink_metadata(&definition_path)
            .with_context(|| format!("Application {name} has no application.yaml"))?;
        if definition_metadata.file_type().is_symlink() || !definition_metadata.is_file() {
            bail!("Application {name} definition is not a regular file");
        }
        read_bundle_directory(&name, &entry.path())?;
        names.push(name);
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::{fs, read_source_cache, source_lock_path};
    use std::cell::Cell;

    #[test]
    fn legacy_cache_reads_retry_under_the_lock_when_it_appears() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(".taku/cache")).unwrap();
        let path = source_lock_path(root.path());
        let reads = Cell::new(0);

        read_source_cache(root.path(), || {
            reads.set(reads.get() + 1);
            if reads.get() == 1 {
                fs::write(&path, [])?;
                anyhow::bail!("cache was replaced during the first read");
            }
            let writer = fs::File::options().read(true).write(true).open(&path)?;
            assert!(matches!(
                writer.try_lock(),
                Err(fs::TryLockError::WouldBlock)
            ));
            Ok(())
        })
        .unwrap();

        assert_eq!(reads.get(), 2);
    }
}
