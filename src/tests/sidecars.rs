//! Tests for the pairing of sidecars with their owners.

use crate::sidecar::{NameIndex, SourceFile};
use crate::testutils::{
    analyzer_with, find_units, path_pattern, patterns, relative, settings, AnalyzerOptions, TempDir,
};
use crate::Analyzer;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Builds an analyzer that knows the given photo and sidecar extensions.
fn sidecar_analyzer(root: &Path, extensions: &[&str], sidecars: &[&str]) -> Analyzer {
    analyzer_with(
        root,
        AnalyzerOptions {
            extensions: extensions.iter().map(|ext| (*ext).to_string()).collect(),
            sidecar_extensions: sidecars.iter().map(|ext| (*ext).to_string()).collect(),
            ..Default::default()
        },
    )
}

fn unit_paths(units: &[SourceFile]) -> Vec<PathBuf> {
    units.iter().map(|unit| unit.path.clone()).collect()
}

fn sidecar_paths(unit: &SourceFile) -> Vec<PathBuf> {
    unit.sidecars
        .iter()
        .map(|sidecar| sidecar.path.clone())
        .collect()
}

#[test]
fn full_name_sidecar_is_claimed_by_its_photo() {
    let dir = TempDir::new("sidecar_full_name");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2"], &["xmp"]);
    let units = find_units(&analyzer, false);

    assert_eq!(relative(&unit_paths(&units), dir.path()), vec!["IMG_1.CR2"]);
    assert_eq!(
        relative(&sidecar_paths(&units[0]), dir.path()),
        vec!["IMG_1.CR2.xmp"]
    );
}

#[test]
fn stem_form_sidecar_is_claimed_by_its_photo() {
    let dir = TempDir::new("sidecar_stem");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2"], &["xmp"]);
    let units = find_units(&analyzer, false);

    assert_eq!(relative(&unit_paths(&units), dir.path()), vec!["IMG_1.CR2"]);
    assert_eq!(
        relative(&sidecar_paths(&units[0]), dir.path()),
        vec!["IMG_1.xmp"]
    );
}

#[test]
fn sidecar_keeps_the_case_of_its_extension() {
    let dir = TempDir::new("sidecar_case");
    dir.create_file("IMG_1.JPG");
    dir.create_file("IMG_1.AAE");

    let analyzer = sidecar_analyzer(dir.path(), &["jpg"], &["aae"]);
    let units = find_units(&analyzer, false);

    assert_eq!(relative(&unit_paths(&units), dir.path()), vec!["IMG_1.JPG"]);
    assert_eq!(
        relative(&sidecar_paths(&units[0]), dir.path()),
        vec!["IMG_1.AAE"]
    );
}

#[test]
fn sidecar_with_two_owners_on_one_stem_is_shared() {
    let dir = TempDir::new("sidecar_shared_scan");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.JPG");
    dir.create_file("IMG_1.xmp");
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2", "jpg"], &["xmp"]);
    let units = find_units(&analyzer, false);

    assert_eq!(
        relative(&unit_paths(&units), dir.path()),
        vec!["IMG_1.CR2", "IMG_1.JPG"]
    );
    // The full-name sidecar belongs to the RAW file alone.
    assert_eq!(
        relative(&sidecar_paths(&units[0]), dir.path()),
        vec!["IMG_1.CR2.xmp"]
    );
    assert!(units[1].sidecars.is_empty());

    for unit in &units {
        assert_eq!(unit.shared.len(), 1);
        assert_eq!(
            relative(&[unit.shared[0].sidecar.path.clone()], dir.path()),
            vec!["IMG_1.xmp"]
        );
        assert_eq!(
            relative(&unit.shared[0].owners, dir.path()),
            vec!["IMG_1.CR2", "IMG_1.JPG"]
        );
    }
    assert!(Arc::ptr_eq(&units[0].shared[0], &units[1].shared[0]));
}

#[test]
fn sidecar_without_a_photo_is_an_ordinary_file() {
    let dir = TempDir::new("sidecar_orphan");
    dir.create_file("IMG_1.CR2");
    dir.create_file("preset.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2"], &["xmp"]);
    let units = find_units(&analyzer, false);

    assert_eq!(
        relative(&unit_paths(&units), dir.path()),
        vec!["IMG_1.CR2", "preset.xmp"]
    );
    assert_eq!(units[1].sidecars.len(), 0);
}

#[test]
fn sidecar_ignores_an_include_pattern() {
    let dir = TempDir::new("sidecar_include");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = analyzer_with(
        dir.path(),
        AnalyzerOptions {
            extensions: vec!["cr2".to_string()],
            sidecar_extensions: vec!["xmp".to_string()],
            included_files: patterns(&[&path_pattern(&["*.CR2"])]),
            ..Default::default()
        },
    );
    let units = find_units(&analyzer, false);

    assert_eq!(relative(&unit_paths(&units), dir.path()), vec!["IMG_1.CR2"]);
    assert_eq!(
        relative(&sidecar_paths(&units[0]), dir.path()),
        vec!["IMG_1.CR2.xmp"]
    );
}

#[test]
fn excluded_sidecar_stays_in_place() {
    let dir = TempDir::new("sidecar_exclude");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = analyzer_with(
        dir.path(),
        AnalyzerOptions {
            extensions: vec!["cr2".to_string()],
            sidecar_extensions: vec!["xmp".to_string()],
            excluded_files: patterns(&[&path_pattern(&["IMG_1.CR2.xmp"])]),
            ..Default::default()
        },
    );
    let units = find_units(&analyzer, false);

    assert_eq!(relative(&unit_paths(&units), dir.path()), vec!["IMG_1.CR2"]);
    assert!(units[0].sidecars.is_empty());
}

#[test]
fn sidecar_of_an_excluded_photo_is_not_claimed() {
    let dir = TempDir::new("sidecar_excluded_owner");
    dir.create_file("IMG_1.CR2");
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = analyzer_with(
        dir.path(),
        AnalyzerOptions {
            extensions: vec!["cr2".to_string()],
            sidecar_extensions: vec!["xmp".to_string()],
            excluded_files: patterns(&[&path_pattern(&["IMG_1.CR2"])]),
            ..Default::default()
        },
    );
    let units = find_units(&analyzer, false);

    assert_eq!(
        relative(&unit_paths(&units), dir.path()),
        vec!["IMG_1.CR2.xmp"]
    );
    assert_eq!(units[0].sidecars.len(), 0);
}

#[test]
fn names_that_differ_only_in_case_are_refused() {
    let mut index = NameIndex::default();

    assert_eq!(index.add("IMG_1.CR2", 0), None);
    assert_eq!(index.add("IMG_1.CR2.xmp", 1), None);
    assert_eq!(index.add("img_1.cr2", 2), Some(0));
}

#[test]
fn sidecar_of_a_name_that_differs_only_in_case_is_not_claimed() {
    let dir = TempDir::new("sidecar_case_collision");
    let upper = dir.create_file("IMG_1.CR2");
    let lower = dir.create_file("img_1.cr2");
    // A file system that ignores case holds the two names as one file.
    if upper.canonicalize().unwrap() == lower.canonicalize().unwrap() {
        return;
    }
    dir.create_file("IMG_1.CR2.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2"], &["xmp"]);
    let units = find_units(&analyzer, false);

    assert!(
        units.iter().all(|unit| unit.sidecars.is_empty()),
        "no name is unique, so no sidecar can be claimed"
    );
    assert_eq!(units.len(), 3);
}

#[test]
fn an_extension_in_both_lists_is_refused() {
    let dir = TempDir::new("sidecar_overlap");
    let settings = settings(
        dir.path(),
        AnalyzerOptions {
            extensions: vec!["cr2".to_string()],
            sidecar_extensions: vec!["xmp".to_string(), "cr2".to_string()],
            ..Default::default()
        },
    );

    let Err(err) = Analyzer::new(settings) else {
        panic!("an extension in both lists must be refused");
    };
    let message = err.to_string();
    assert!(message.contains("cr2"), "message: {message}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_sidecar_is_skipped_when_links_are_not_followed() {
    let dir = TempDir::new("sidecar_symlink");
    let edits = dir.create_file("elsewhere/edits.xmp");
    dir.create_file("scan/IMG_1.CR2");
    dir.symlink_file(&edits, "scan/IMG_1.CR2.xmp");

    let options = |dont_follow_symlinked_files| AnalyzerOptions {
        source_dirs: vec![dir.path().join("scan")],
        extensions: vec!["cr2".to_string()],
        sidecar_extensions: vec!["xmp".to_string()],
        dont_follow_symlinked_files,
        ..Default::default()
    };

    let units = find_units(&analyzer_with(dir.path(), options(true)), false);
    assert_eq!(units.len(), 1, "the link is neither a sidecar nor a unit");
    assert!(units[0].sidecars.is_empty());

    // A followed link is paired, under the path it resolves to.
    let units = find_units(&analyzer_with(dir.path(), options(false)), false);
    assert_eq!(units.len(), 1);
    assert_eq!(
        sidecar_paths(&units[0]),
        vec![edits.canonicalize().unwrap()]
    );
}

#[test]
fn a_sidecar_pairs_only_within_its_own_directory() {
    let dir = TempDir::new("sidecar_recursive");
    dir.create_file("IMG_1.CR2");
    dir.create_file("sub/IMG_1.CR2.xmp");
    dir.create_file("sub/IMG_2.CR2");
    dir.create_file("IMG_2.CR2.xmp");
    dir.create_file("sub/IMG_3.CR2");
    dir.create_file("sub/IMG_3.CR2.xmp");

    let analyzer = sidecar_analyzer(dir.path(), &["cr2"], &["xmp"]);
    let units = find_units(&analyzer, true);

    let paired = units
        .iter()
        .filter(|unit| !unit.sidecars.is_empty())
        .map(|unit| relative(std::slice::from_ref(&unit.path), dir.path()).remove(0))
        .collect::<Vec<_>>();
    assert_eq!(paired, vec!["sub/IMG_3.CR2"]);
    assert_eq!(
        relative(&unit_paths(&units), dir.path()),
        vec![
            "IMG_1.CR2",
            "IMG_2.CR2.xmp",
            "sub/IMG_1.CR2.xmp",
            "sub/IMG_2.CR2",
            "sub/IMG_3.CR2",
        ]
    );
}
