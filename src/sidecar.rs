//! Files that belong to a photo and carry its editing data, not image data.
//!
//! A sidecar has no date of its own, so it cannot be sorted like a photo. It is
//! sorted as part of the photo that owns it: its target is the target of the
//! photo with the sidecar extension appended.
//!
//! The scan pairs a photo with its sidecars while it holds the listing of one
//! directory. [`NameIndex`] and [`pair`] hold that logic without touching the
//! file system, so the pairing is independent of the processing order.
//!
//! A sidecar in the stem form, such as `IMG_1.xmp`, can belong to more than one
//! photo, for example `IMG_1.CR2` and `IMG_1.JPG`. Such a [`SharedSidecar`] is
//! sorted once the last of its photos is placed, and only when all of them got
//! the same target stem. [`SharedSidecars`] keeps track of that.

use log::{debug, warn};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How the name of a sidecar carries the name of its owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarForm {
    /// The sidecar extension follows the whole owner file name, as in
    /// `IMG_6246.CR2.xmp`.
    FullName,
    /// The sidecar extension follows the owner file name without the extension
    /// of the owner, as in `IMG_6246.xmp`.
    Stem,
}

/// One sidecar of a photo.
#[derive(Debug, Clone)]
pub struct Sidecar {
    /// The source file.
    pub path: PathBuf,
    /// How the name of the file carries the name of its owner.
    pub form: SidecarForm,
}

impl Sidecar {
    /// Builds a sidecar from its source path and the form of its name.
    pub fn new(path: PathBuf, form: SidecarForm) -> Sidecar {
        Sidecar { path, form }
    }

    /// The target of the sidecar, derived from the target of its owner.
    ///
    /// The extension keeps the spelling of the source, for example `xmp` or
    /// `XMP`.
    pub fn target(&self, owner_target: &Path) -> PathBuf {
        let extension = self.path.extension().unwrap_or_default();
        match self.form {
            SidecarForm::Stem => owner_target.with_extension(extension),
            SidecarForm::FullName => {
                let mut name = owner_target.file_name().unwrap_or_default().to_os_string();
                name.push(".");
                name.push(extension);
                owner_target.with_file_name(name)
            }
        }
    }
}

/// A sidecar in the stem form whose stem belongs to more than one photo.
#[derive(Debug)]
pub struct SharedSidecar {
    /// The sidecar. Its form is [`SidecarForm::Stem`].
    pub sidecar: Sidecar,
    /// The source paths of all photos that share the stem.
    pub owners: Vec<PathBuf>,
}

/// One photo and the sidecars it owns.
///
/// The scan produces one value per file that it hands to the analysis. Both the
/// streaming mode and the batch mode therefore work on the same units.
#[derive(Debug, Clone)]
pub struct SourceFile {
    /// The source file. It is not a sidecar.
    pub path: PathBuf,
    /// The sidecars that belong to this file alone, in the order in which the
    /// pairing found them.
    pub sidecars: Vec<Sidecar>,
    /// The sidecars that this file shares with other photos of its directory.
    pub shared: Vec<Arc<SharedSidecar>>,
}

impl SourceFile {
    /// A file without sidecars.
    pub fn new(path: PathBuf) -> SourceFile {
        SourceFile {
            path,
            sidecars: Vec::new(),
            shared: Vec::new(),
        }
    }

    /// Reports the sidecars of this unit as unsorted, with the reason.
    ///
    /// A sidecar is sorted only as part of its owner. When the owner is skipped
    /// or fails, the sidecars stay in place and the user needs to know why.
    /// Shared sidecars are reported by [`SharedSidecars::unsorted`].
    pub fn report_unplanned_sidecars(&self, reason: &str) {
        for sidecar in &self.sidecars {
            warn!(
                "Sidecar {} was not sorted: {reason} ({})",
                sidecar.path.display(),
                self.path.display()
            );
        }
    }
}

/// What became of a shared sidecar after one of its photos was placed.
#[derive(Debug, PartialEq, Eq)]
pub enum SharedState {
    /// Other photos of the sidecar are not placed yet.
    Waiting,
    /// All photos are placed and agree on this target for the sidecar.
    Ready(PathBuf),
    /// All photos are placed, but they disagree on the target of the sidecar.
    Conflict(String),
}

/// The shared sidecars of a run whose photos are not all placed yet.
#[derive(Debug, Default)]
pub struct SharedSidecars {
    /// By source path of the sidecar: the sidecar and the targets that its
    /// photos placed so far ask for.
    pending: HashMap<PathBuf, (Arc<SharedSidecar>, Vec<PathBuf>)>,
}

impl SharedSidecars {
    /// Records that one photo of `shared` was placed at `owner_target`.
    ///
    /// The last photo decides: when every photo asks for the same sidecar
    /// target, the sidecar is ready to be sorted to it.
    pub fn owner_placed(
        &mut self,
        shared: &Arc<SharedSidecar>,
        owner_target: &Path,
    ) -> SharedState {
        let (_, targets) = self
            .pending
            .entry(shared.sidecar.path.clone())
            .or_insert_with(|| (Arc::clone(shared), Vec::new()));
        targets.push(shared.sidecar.target(owner_target));
        if targets.len() < shared.owners.len() {
            return SharedState::Waiting;
        }

        let Some((_, targets)) = self.pending.remove(&shared.sidecar.path) else {
            return SharedState::Waiting;
        };
        if targets.iter().all(|target| *target == targets[0]) {
            return SharedState::Ready(targets[0].clone());
        }

        SharedState::Conflict(format!(
            "its photos {} get names with different stems, so the sidecar would match only one of them. The sidecar is left in place.",
            join(&shared.owners)
        ))
    }

    /// The shared sidecars that were not sorted because one of their photos
    /// was not placed, with the reason.
    pub fn unsorted(self) -> Vec<(PathBuf, String)> {
        let mut unsorted = self
            .pending
            .into_values()
            .map(|(shared, _)| {
                (
                    shared.sidecar.path.clone(),
                    format!(
                        "not every photo that shares its name was sorted ({}). The sidecar is left in place.",
                        join(&shared.owners)
                    ),
                )
            })
            .collect::<Vec<_>>();
        unsorted.sort();
        unsorted
    }
}

fn join(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The result of looking up a name in a [`NameIndex`].
#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    /// No entry has this name.
    Missing,
    /// Exactly one entry has this name.
    Unique(usize),
    /// More than one entry has this name when case is ignored.
    Ambiguous,
}

/// The file names of one directory, indexed for the pairing.
///
/// Names are compared without case, like the extension lists. A name that
/// appears twice with different case is not unique, and the pairing refuses to
/// use it.
#[derive(Debug, Default)]
pub struct NameIndex {
    files: HashMap<String, Vec<usize>>,
}

impl NameIndex {
    /// Adds the entry at `index` under its name.
    ///
    /// Returns the index of an entry that already carries the same name with
    /// other case.
    pub fn add<N: AsRef<OsStr>>(&mut self, name: N, index: usize) -> Option<usize> {
        let indexes = self.files.entry(lowercase(name.as_ref())).or_default();
        indexes.push(index);
        (indexes.len() > 1).then(|| indexes[0])
    }

    fn lookup(&self, name: &str) -> Lookup {
        match self
            .files
            .get(&lowercase(OsStr::new(name)))
            .map(Vec::as_slice)
        {
            None | Some([]) => Lookup::Missing,
            Some([index]) => Lookup::Unique(*index),
            Some(_) => Lookup::Ambiguous,
        }
    }
}

/// What the pairing found for one owner.
#[derive(Debug, Default)]
pub struct Pairing {
    /// The entries that belong to this owner alone, with the form of their
    /// names.
    pub sidecars: Vec<(usize, SidecarForm)>,
    /// The entries in the stem form that this owner shares with the other
    /// owners of its stem.
    pub shared: Vec<usize>,
}

/// Pairs a photo file with its sidecar files.
///
/// A sidecar belongs to the owner whose name it carries. The full-name form
/// appends the sidecar extension to the whole owner name, as in
/// `IMG_6246.CR2.xmp`. The stem form appends it to the owner name without the
/// owner extension, as in `IMG_6246.xmp`. Both forms are checked. A stem form
/// sidecar whose stem has more than one owner is shared by all of them.
///
/// A name that the directory holds in two spellings that differ only in case
/// has no unique partner, so the pairing skips it and warns.
///
/// # Arguments
/// * `owner`: The file name of the photo.
/// * `extensions`: The extensions that a sidecar can have.
/// * `index`: The file names of the directory that holds the photo.
/// * `owners_per_stem`: For each lowercase stem of the directory, how many
///   owners carry it.
pub fn pair(
    owner: &OsStr,
    extensions: &[String],
    index: &NameIndex,
    owners_per_stem: &HashMap<String, usize>,
) -> Pairing {
    let mut pairing = Pairing::default();
    let Some(owner) = owner.to_str() else {
        debug!(
            "The file name {owner:?} is not valid UTF-8, so none of its sidecars can be paired."
        );
        return pairing;
    };

    let stem = Path::new(owner)
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or(owner);
    let shared_stem = owners_per_stem
        .get(&lowercase(OsStr::new(stem)))
        .is_some_and(|count| *count > 1);
    let owner_is_unique = index.lookup(owner) != Lookup::Ambiguous;

    let candidates = extensions
        .iter()
        .map(|extension| (format!("{owner}.{extension}"), SidecarForm::FullName))
        .chain(
            extensions
                .iter()
                .map(|extension| (format!("{stem}.{extension}"), SidecarForm::Stem)),
        );

    let mut taken = HashSet::new();
    for (candidate, form) in candidates {
        let position = match index.lookup(&candidate) {
            Lookup::Missing => continue,
            Lookup::Ambiguous => {
                warn!("The sidecar {candidate} of {owner} is not sorted: its directory holds more than one file of this name when case is ignored.");
                continue;
            }
            Lookup::Unique(position) => position,
        };
        if !owner_is_unique {
            warn!("The sidecar {candidate} is not sorted: its directory holds more than one file named {owner} when case is ignored.");
            continue;
        }
        if !taken.insert(position) {
            continue;
        }
        if form == SidecarForm::Stem && shared_stem {
            pairing.shared.push(position);
        } else {
            pairing.sidecars.push((position, form));
        }
    }

    pairing
}

/// Lowercases a name for comparison.
fn lowercase(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}
