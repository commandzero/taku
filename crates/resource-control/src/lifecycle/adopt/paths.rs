use crate::canonical::{
    Selection, display_name_value, list_inventory_with_resolved, reject_symlink_components,
    resource_directory_in_namespace, resource_path, safe_filename, short_id,
    write_canonical_resource,
};
use crate::lifecycle::deletion_markers;
use crate::observe::{RemoteDiscovery, RemoteEntry, hash};
use crate::{DisplayNameStrategy, ResourceType};
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

// Leave space within the 255-byte NAME_MAX for a 65-byte collision suffix and
// the longest sidecar (25 bytes for the projected ".{pid}.taku.previous" backup).
const MAX_STEM_LEN: usize = 160;
const SHORT_DIGEST_LEN: usize = 8;

pub(super) fn store_resources(
    discovery: &RemoteDiscovery,
    items: &[RemoteEntry],
    selection: &Selection,
) -> Result<()> {
    if let Some((_, marker)) = deletion_markers(&discovery.root, selection)?.first() {
        bail!(
            "Resource {} already has a pending Deletion Marker",
            marker.id
        );
    }
    let mut names = BTreeSet::new();
    let mut destinations = Vec::with_capacity(items.len());
    for item in items {
        let rt = discovery
            .application(&item.target)?
            .resource_type(&item.resource_type)?;
        let directory = resource_directory_in_namespace(
            &discovery.root,
            &discovery.project,
            &item.environment,
            &item.target,
            item.namespace.as_deref(),
            &item.resource_type,
        );
        let display = display_name(item, rt);
        if rt.display_name.unique && !names.insert((directory.clone(), display.clone())) {
            bail!("Display Name collision for {display}");
        }
        destinations.push(Destination::new(
            item,
            rt,
            &directory,
            &display,
            &discovery.project.resource_format,
        )?);
    }
    check_existing_names(discovery, selection, &names)?;
    reserve_paths(&discovery.root, &mut destinations)?;
    for destination in destinations {
        write_canonical_resource(&destination.path, &destination.item.value, destination.rt)?;
    }
    Ok(())
}

fn display_name(item: &RemoteEntry, rt: &ResourceType) -> String {
    let id = crate::canonical::display_id(&item.value, rt, &item.id);
    let name = display_name_value(&item.value, &rt.display_name).unwrap_or_else(|| id.to_owned());
    match rt.display_name.strategy {
        DisplayNameStrategy::Id => item.id.clone(),
        DisplayNameStrategy::Name => name,
        DisplayNameStrategy::NameId => format!("{}-{}", name, short_id(id)),
    }
}

fn check_existing_names(
    discovery: &RemoteDiscovery,
    selection: &Selection,
    names: &BTreeSet<(PathBuf, String)>,
) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    // Exact Add IDs exclude other local Resources, even if they share a Display Name.
    let mut scope = selection.clone();
    scope.ids.clear();
    let local = list_inventory_with_resolved(&discovery.root, &scope, Some(&discovery.resolved))?;
    for entry in local {
        let directory = resource_directory_in_namespace(
            &discovery.root,
            &discovery.project,
            &entry.environment,
            &entry.target,
            entry.namespace.as_deref(),
            &entry.resource_type,
        );
        if names.contains(&(directory, entry.display_name.clone())) {
            bail!("Display Name collision for {}", entry.display_name);
        }
    }
    Ok(())
}

struct Destination<'a> {
    item: &'a RemoteEntry,
    rt: &'a ResourceType,
    path: PathBuf,
}

impl<'a> Destination<'a> {
    fn new(
        item: &'a RemoteEntry,
        rt: &'a ResourceType,
        directory: &Path,
        display: &str,
        format: &crate::ResourceFormat,
    ) -> Result<Self> {
        let mut filename = safe_filename(display);
        if filename.is_empty() {
            filename = format!("resource-{:.SHORT_DIGEST_LEN$}", hash(item.id.as_bytes()));
        } else if filename.len() > MAX_STEM_LEN {
            // safe_filename returns only ASCII, so the byte limit is a char boundary.
            let prefix = filename
                .get(..MAX_STEM_LEN - 1 - SHORT_DIGEST_LEN)
                .context("invalid Resource filename boundary")?
                .trim_end_matches('-');
            let digest = hash(item.id.as_bytes());
            filename = format!("{prefix}-{digest:.SHORT_DIGEST_LEN$}");
        }
        if rt.filesystem.is_none() {
            filename.push_str(match format {
                crate::ResourceFormat::Json => ".json",
                crate::ResourceFormat::Toon => ".toon",
            });
        }
        let path = resource_path(directory, &item.value, rt, &filename)?;
        Ok(Self { item, rt, path })
    }

    fn disambiguate(&mut self, root: &Path, reserved: &mut BTreeSet<OsString>) -> Result<()> {
        let digest = hash(self.item.id.as_bytes());
        let stem = self
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .context("invalid Resource filename")?;
        let stem = (0..=stem.len().min(MAX_STEM_LEN))
            .rev()
            .find_map(|end| stem.get(..end))
            .context("invalid Resource filename boundary")?;
        let extension = if self.rt.filesystem.is_some() {
            ""
        } else {
            match self.path.extension().and_then(|e| e.to_str()) {
                Some("toon") => ".toon",
                _ => ".json",
            }
        };
        for length in [SHORT_DIGEST_LEN, 16, 32, 64] {
            let filename = format!("{stem}-{digest:.length$}{extension}");
            let candidate = self.path.with_file_name(filename);
            if reserve(root, &candidate, reserved)? {
                self.path = candidate;
                return Ok(());
            }
        }
        bail!(
            "Resource destination already exists: {}",
            self.path.display()
        )
    }
}

fn reserve_paths(root: &Path, destinations: &mut [Destination<'_>]) -> Result<()> {
    // Remote entries are in identity order. Reserve all preferred paths before
    // assigning any suffix, so a fallback cannot take another Resource's name.
    let mut reserved = BTreeSet::new();
    let mut collisions = Vec::new();
    for destination in destinations {
        if !reserve(root, &destination.path, &mut reserved)? {
            collisions.push(destination);
        }
    }
    for destination in collisions {
        destination.disambiguate(root, &mut reserved)?;
    }
    Ok(())
}

fn reserve(root: &Path, path: &Path, reserved: &mut BTreeSet<OsString>) -> Result<bool> {
    reject_symlink_components(root, path)?;
    // Remove derives a marker from this same stem, regardless of the file format.
    let marker = path.with_extension("delete.yaml");
    reject_symlink_components(root, &marker)?;
    if marker.try_exists()? {
        return Ok(false);
    }
    let projected = path.extension().is_none();
    if path.try_exists()? {
        ensure!(
            if projected {
                path.is_dir()
            } else {
                path.is_file()
            },
            "Resource destination has the wrong file type: {}",
            path.display()
        );
        return Ok(false);
    }
    if !projected {
        let staging = path.with_extension("taku.tmp");
        reject_symlink_components(root, &staging)?;
        ensure!(
            !staging.try_exists()?,
            "Resource staging file already exists: {}",
            staging.display()
        );
    }
    Ok(reserved.insert(path.as_os_str().to_ascii_lowercase()))
}
