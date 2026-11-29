//! Computation of all target paths before the first file is touched.
//!
//! The target name of a file depends on its analysis, so the analysis runs
//! first, and in multi-threaded mode it runs in parallel. The plan then resolves
//! the name collisions in a single thread. This has two effects:
//!
//! * The de-duplication decision never sees a target file that is still being
//!   written, because no file is written while the plan is built. Two source
//!   files are compared against each other while both are complete.
//! * The result does not depend on the order in which the analyses finished.
//!   The plan is built in the sorted order of the source paths, so the
//!   `{dup}` numbers are stable between runs.
//!
//! Only after the plan exists are the file actions executed, in parallel. A
//! photo and its sidecars form one [`UnitPlan`] that is executed as a whole.

use crate::action::{ActionMode, ActualAction};
use crate::analysis::name_formatters::{BracketInfo, NameFormatterInvocationInfo};
use crate::sidecar::{SharedSidecars, SharedState, SourceFile};
use crate::{streams_equal, Analyzer};
use anyhow::{anyhow, Result};
use log::{debug, info, trace, warn};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

/// One analysed file, ready to be planned.
pub struct AnalyzedFile {
    /// The source file and its sidecars.
    pub unit: SourceFile,
    /// The result of the analysis of the source file.
    pub info: NameFormatterInvocationInfo<'static>,
    /// The bracketing information. It stays empty for a file outside a
    /// bracketed photo set.
    pub bracket: Option<BracketInfo<'static>>,
}

/// The action that the plan assigns to a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanKind {
    /// Perform the configured action from the source to the target.
    Action,
    /// The source has the same content as the target. Nothing is written. In
    /// move mode the source file is removed, in all other modes it is left
    /// alone.
    DropDuplicate,
}

/// One line of the plan.
#[derive(Debug, Clone)]
pub struct PlanEntry {
    /// The source file.
    pub source: PathBuf,
    /// The target file.
    pub target: PathBuf,
    /// What to do with the source file.
    pub kind: PlanKind,
}

/// The entries and the errors for one photo and its sidecars.
#[derive(Debug, Default)]
pub struct UnitPlan {
    /// The entries to execute. The entry of the photo comes first, the
    /// sidecars follow. A sidecar is executed only when its photo succeeded.
    pub entries: Vec<PlanEntry>,
    /// The sidecars that the planner left unplanned, with the reason.
    pub errors: Vec<(PathBuf, String)>,
}

/// The plan for one run.
#[derive(Debug, Default)]
pub struct Plan {
    /// The units to execute. Each unit is one photo with its sidecars.
    pub units: Vec<UnitPlan>,
    /// Files that could not be planned, with the reason.
    pub errors: Vec<(PathBuf, String)>,
}

impl Plan {
    /// All entries of all units, in plan order.
    pub fn entries(&self) -> Vec<&PlanEntry> {
        self.units.iter().flat_map(|unit| &unit.entries).collect()
    }
}

/// One group of source files that have the same content.
struct ContentClass {
    /// A source file that represents the content of this class.
    representative: PathBuf,
}

/// All content classes that claim one target path.
#[derive(Default)]
struct TargetSlot {
    classes: Vec<ContentClass>,
}

/// Whether a candidate target path is free, holds the same content, or holds
/// other content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Claim {
    /// No file and no plan entry uses the path.
    Free,
    /// The path holds the same content as the source.
    Identical,
    /// The path is used by other content.
    Taken,
}

/// Where the planner looks up whether a target path is taken.
enum Existing {
    /// Batch mode: one `read_dir` snapshot per target directory, taken on
    /// demand. Only another process can change the directory after that.
    Snapshot(HashMap<PathBuf, HashSet<OsString>>),
    /// Streaming mode: ask the file system for every candidate path.
    Directory,
}

/// Computes target paths for a run and remembers which paths are already
/// claimed.
///
/// In batch mode the caller analyses all files first, then calls
/// [`Planner::plan`]. In streaming mode the caller analyses one file at a time
/// and calls [`Planner::resolve_unit`] for each of them.
pub struct Planner<'a> {
    analyzer: &'a Analyzer,
    existing: Existing,
    slots: HashMap<PathBuf, TargetSlot>,
}

impl<'a> Planner<'a> {
    /// Creates a planner for a batch of files. The directories of the target
    /// tree are read once per directory, when the first file needs them.
    pub fn batch(analyzer: &'a Analyzer) -> Planner<'a> {
        Planner {
            analyzer,
            existing: Existing::Snapshot(HashMap::new()),
            slots: HashMap::new(),
        }
    }

    /// Creates a planner for a single file that is analysed and executed right
    /// away. The file system is asked for every candidate path.
    pub fn streaming(analyzer: &'a Analyzer) -> Planner<'a> {
        Planner {
            analyzer,
            existing: Existing::Directory,
            slots: HashMap::new(),
        }
    }

    /// Computes the plan for a batch of files. When the result must be
    /// reproducible, sort the files by source path before calling this. The
    /// order of `files` decides the `{dup}` numbers.
    pub fn plan(&mut self, files: Vec<AnalyzedFile>) -> Plan {
        let mut plan = Plan::default();
        let mut shared = SharedSidecars::default();

        for file in files {
            let AnalyzedFile {
                unit,
                info,
                bracket,
            } = file;
            // The analysis result is owned, the bracketing information is not.
            // Shortening the lifetime of the analysis result here is enough to
            // attach the bracketing information.
            let mut info: NameFormatterInvocationInfo<'_> = info;
            info.bracket_info = bracket.as_ref();

            match self.resolve_unit(&unit, &mut info, &mut shared) {
                Ok(mut resolved) => {
                    plan.errors.append(&mut resolved.errors);
                    plan.units.push(resolved);
                }
                Err(err) => {
                    plan.errors.push((unit.path.clone(), err.to_string()));
                    for sidecar in &unit.sidecars {
                        plan.errors.push((
                            sidecar.path.clone(),
                            format!("The photo {} was not planned: {err}", unit.path.display()),
                        ));
                    }
                }
            }
        }

        plan.errors.extend(shared.unsorted());
        plan
    }

    /// Computes the target paths of one photo and of the sidecars it owns, and
    /// claims them.
    ///
    /// A candidate path is tried in ascending `{dup}` order. The photo and its
    /// sidecars move to the next `{dup}` number together, so a sidecar always
    /// keeps the name of its photo:
    ///
    /// * A photo target that holds other content is skipped.
    /// * A photo target that holds the same content makes the photo a
    ///   duplicate. Its sidecars are placed next to the existing photo. A
    ///   sidecar target that holds different content there is a conflicting
    ///   edit of the same photo, so that sidecar is left in place.
    /// * A free photo target is skipped as well when a sidecar target next to
    ///   it holds other content, unless the format string has no `{dup}`. Then
    ///   the photo is placed and that sidecar is left in place.
    ///
    /// A shared sidecar is reported to `shared`. When this is the last of its
    /// photos, the sidecar is planned as part of this unit.
    ///
    /// # Errors
    ///
    /// Returns an error if the format string ignores `{dup}` and the first
    /// candidate path is taken by content that differs. The errors of the
    /// sidecars are in [`UnitPlan::errors`].
    pub fn resolve_unit(
        &mut self,
        unit: &SourceFile,
        info: &mut NameFormatterInvocationInfo,
        shared: &mut SharedSidecars,
    ) -> Result<UnitPlan> {
        let source = unit.path.as_path();
        let mut counter = 0u32;
        let mut previous: Option<PathBuf> = None;

        loop {
            info.duplicate_counter = (counter > 0).then_some(counter);
            let candidate = self.analyzer.target_path(info)?;
            // The format string has no {dup} when the next number gives the
            // same name. Then this candidate is the only one there is.
            let last_candidate = previous.as_ref() == Some(&candidate);

            let owner = self.claim(source, &candidate)?;
            if owner == Claim::Taken {
                if last_candidate {
                    return Err(anyhow!(
                        "Target file {} already exists; content differs. Consider providing the {{:dup}} format specifier to the format string to resolve duplicate naming.",
                        candidate.display()
                    ));
                }
                trace!(
                    "Target file {} holds other content, trying the next name",
                    candidate.display()
                );
                previous = Some(candidate);
                counter += 1;
                continue;
            }

            let mut sidecars = Vec::with_capacity(unit.sidecars.len());
            for sidecar in &unit.sidecars {
                let target = sidecar.target(&candidate);
                let claim = self.claim(&sidecar.path, &target)?;
                sidecars.push((sidecar, target, claim));
            }

            let sidecar_taken = sidecars.iter().any(|(_, _, claim)| *claim == Claim::Taken);
            if sidecar_taken && owner == Claim::Free && !last_candidate {
                trace!(
                    "A sidecar target next to {} holds other content, trying the next name",
                    candidate.display()
                );
                previous = Some(candidate);
                counter += 1;
                continue;
            }

            let mut plan = UnitPlan::default();
            plan.entries
                .push(self.take(source, candidate.clone(), owner, counter > 0));

            for (sidecar, target, claim) in sidecars {
                if claim != Claim::Taken {
                    plan.entries
                        .push(self.take(&sidecar.path, target, claim, false));
                } else if owner == Claim::Identical {
                    plan.errors.push((
                        sidecar.path.clone(),
                        format!(
                            "The target {} already holds a different sidecar of the same photo. The sidecar is left in place.",
                            target.display()
                        ),
                    ));
                } else {
                    plan.errors.push((
                        sidecar.path.clone(),
                        format!(
                            "The target {} holds other content, and the format string has no {{dup}} to choose another name. The sidecar is left in place.",
                            target.display()
                        ),
                    ));
                }
            }

            for sidecar in &unit.shared {
                match shared.owner_placed(sidecar, &candidate) {
                    SharedState::Waiting => {}
                    SharedState::Ready(target) => {
                        let source = &sidecar.sidecar.path;
                        match self.claim(source, &target)? {
                            Claim::Taken => plan.errors.push((
                                source.clone(),
                                format!(
                                    "The target {} holds other content. The sidecar is left in place.",
                                    target.display()
                                ),
                            )),
                            claim => plan.entries.push(self.take(source, target, claim, false)),
                        }
                    }
                    SharedState::Conflict(reason) => {
                        plan.errors.push((sidecar.sidecar.path.clone(), reason));
                    }
                }
            }

            return Ok(plan);
        }
    }

    /// Looks up whether the plan or the file system already has `candidate`.
    ///
    /// A candidate that holds the same content as `source` is a duplicate, any
    /// other candidate is taken. If the candidate is claimed by the plan, the
    /// source is compared with the sources that claimed it. If it exists on
    /// disk, the source is compared with the file on disk.
    fn claim(&mut self, source: &Path, candidate: &Path) -> Result<Claim> {
        let identical = if self.slots.contains_key(candidate) {
            self.compare_with_slot(source, candidate)?
        } else if self.exists(candidate) {
            same_content(candidate, source)?
        } else {
            return Ok(Claim::Free);
        };

        Ok(if identical {
            Claim::Identical
        } else {
            Claim::Taken
        })
    }

    /// Turns a free or identical claim into a plan entry. A free target is
    /// recorded, so later sources see it as taken.
    fn take(&mut self, source: &Path, target: PathBuf, claim: Claim, numbered: bool) -> PlanEntry {
        let kind = if claim == Claim::Identical {
            debug!(
                "De-duplicating file {} because it is identical to the target file {}.",
                source.display(),
                target.display()
            );
            PlanKind::DropDuplicate
        } else {
            self.slots.insert(
                target.clone(),
                TargetSlot {
                    classes: vec![ContentClass {
                        representative: source.to_path_buf(),
                    }],
                },
            );
            if numbered {
                info!("De-duplicated target file: {}", target.display());
            }
            PlanKind::Action
        };

        PlanEntry {
            source: source.to_path_buf(),
            target,
            kind,
        }
    }

    /// Compares `source` with every content class that claims `target`. Returns
    /// `true` and records the source if the content of one class matches.
    fn compare_with_slot(&mut self, source: &Path, target: &Path) -> Result<bool> {
        let Some(slot) = self.slots.get_mut(target) else {
            return Ok(false);
        };

        for class in &mut slot.classes {
            if same_content(&class.representative, source)? {
                return Ok(true);
            }
        }

        Ok(false)
    }

    /// Returns whether `target` exists. In batch mode the answer comes from a
    /// snapshot of the directory, which is read once.
    fn exists(&mut self, target: &Path) -> bool {
        let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
            return target.exists();
        };

        match &mut self.existing {
            Existing::Directory => target.exists(),
            Existing::Snapshot(cache) => {
                let names = cache.entry(parent.to_path_buf()).or_insert_with(|| {
                    match fs::read_dir(parent) {
                        Ok(entries) => entries
                            .filter_map(std::result::Result::ok)
                            .map(|entry| entry.file_name())
                            .collect(),
                        // The directory does not exist yet. It is created during
                        // execution if --mkdir is set.
                        Err(_) => HashSet::new(),
                    }
                });

                names.contains(name)
            }
        }
    }
}

/// Compares the content of two complete files.
///
/// The size is compared first, and a hardlink is recognised by its device and
/// inode number, so the content is only read when both say nothing.
fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let meta_a = fs::metadata(a)?;
    let meta_b = fs::metadata(b)?;

    if meta_a.len() != meta_b.len() {
        return Ok(false);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta_a.dev() == meta_b.dev() && meta_a.ino() == meta_b.ino() {
            return Ok(true);
        }
    }

    streams_equal(File::open(a)?, File::open(b)?)
}

impl Analyzer {
    /// Executes one line of the plan.
    ///
    /// # Errors
    ///
    /// Returns an error if the action fails or if the source of a duplicate
    /// cannot be removed in move mode.
    pub fn execute_entry(&self, entry: &PlanEntry) -> Result<()> {
        match entry.kind {
            PlanKind::Action => crate::action::file_action(
                &entry.source,
                &entry.target,
                &self.settings.action_type,
                self.settings.mkdir,
            ),
            PlanKind::DropDuplicate => match self.settings.action_type {
                ActionMode::Execute(ActualAction::Move) => {
                    fs::remove_file(&entry.source).map_err(|err| {
                        anyhow!(
                            "Failed to remove source file during de-duplication: {}: {err}",
                            entry.source.display()
                        )
                    })
                }
                ActionMode::Execute(
                    ActualAction::Copy
                    | ActualAction::Hardlink
                    | ActualAction::RelativeSymlink
                    | ActualAction::AbsoluteSymlink,
                )
                | ActionMode::DryRun(_) => Ok(()),
            },
        }
    }

    /// Executes one photo and then its sidecars.
    ///
    /// The sidecars are executed only when the photo succeeded, so a sidecar
    /// never reaches a target without its photo. The error of a sidecar is
    /// logged and does not stop the other sidecars.
    ///
    /// # Errors
    ///
    /// Returns the error of the photo.
    pub fn execute_unit(&self, unit: &UnitPlan) -> Result<()> {
        let Some((photo, sidecars)) = unit.entries.split_first() else {
            return Ok(());
        };

        if let Err(err) = self.execute_entry(photo) {
            for sidecar in sidecars {
                warn!(
                    "Sidecar {} was not sorted: its photo {} failed",
                    sidecar.source.display(),
                    photo.source.display()
                );
            }
            return Err(err);
        }

        for sidecar in sidecars {
            if let Err(err) = self.execute_entry(sidecar) {
                log::error!("Error processing file {}: {err}", sidecar.source.display());
            }
        }

        Ok(())
    }
}
