//! Tests for the target names of sidecars.

use crate::action::{ActionMode, ActualAction};
use crate::analysis::exif2date::ExifDateType;
use crate::analysis::filename2date::NaiveFileNameParser;
use crate::analysis::name_formatters::{
    BracketInfo, BracketedFormat, BracketingFormattingPriority, FormatDate, FormatDuplicate,
    FormatExtension, FormatName,
};
use crate::sidecar::{SharedSidecar, Sidecar, SidecarForm, SourceFile};
use crate::target_plan::{AnalyzedFile, Plan, PlanEntry, PlanKind, Planner};
use crate::testutils::TempDir;
use crate::{AnalysisType, Analyzer, AnalyzerSettings};
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// The photo that most tests sort. It carries the date `20240101_120000`,
/// which the target name shows as `20240101-120000`.
const PHOTO: &str = "20240101_120000_photo.CR2";
const PHOTO_TARGET: &str = "20240101-120000_photo.CR2";
/// The sidecar of [`PHOTO`] in the full-name form.
const SIDECAR: &str = "20240101_120000_photo.CR2.xmp";

fn write(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dir");
    }
    fs::write(path, content).expect("write file");
}

fn analyzer(target: &Path, action: ActionMode, format: &str) -> Analyzer {
    build(settings(target, action, format))
}

fn settings(target: &Path, action: ActionMode, format: &str) -> AnalyzerSettings {
    AnalyzerSettings {
        analysis_type: AnalysisType::OnlyName,
        exif_date_type: ExifDateType::Creation,
        time_zone: crate::analysis::time_zone::TimeZone::default(),
        output_time_zone: crate::analysis::time_zone::TimeZone::default(),
        source_dirs: Vec::new(),
        target_dir: target.to_path_buf(),
        recursive_source: true,
        fast: false,
        dont_follow_symlinked_dirs: false,
        dont_follow_symlinked_files: false,
        file_format: format.to_string(),
        nodate_file_format: format.to_string(),
        unknown_file_format: None,
        bracketed_file_format: None,
        date_format: "%Y%m%d-%H%M%S".to_string(),
        bracketing_formatting: BracketingFormattingPriority::default(),
        extensions: vec!["cr2".to_string(), "jpg".to_string()],
        sidecar_extensions: vec!["xmp".to_string()],
        #[cfg(feature = "video")]
        video_extensions: Vec::new(),
        action_type: action,
        mkdir: false,
        excluded_files: Vec::new(),
        included_files: Vec::new(),
    }
}

fn build(settings: AnalyzerSettings) -> Analyzer {
    let mut analyzer = Analyzer::new(settings).expect("create analyzer");
    analyzer.add_transformer(NaiveFileNameParser::default());
    analyzer.add_formatter(BracketedFormat::default());
    analyzer.add_formatter(FormatName::default());
    analyzer.add_formatter(FormatDuplicate::default());
    analyzer.add_formatter(FormatDate::default());
    analyzer.add_formatter(FormatExtension::default());
    analyzer
}

/// Builds one unit from a photo and the names of its sidecars.
fn unit(analyzer: &Analyzer, source: &Path, sidecars: &[(&str, SidecarForm)]) -> AnalyzedFile {
    let mut file = SourceFile::new(source.to_path_buf());
    file.sidecars = sidecars
        .iter()
        .map(|(name, form)| Sidecar::new(source.with_file_name(name), *form))
        .collect();
    analyzed(analyzer, file)
}

fn analyzed(analyzer: &Analyzer, unit: SourceFile) -> AnalyzedFile {
    let info = analyzer
        .analyze_context(&unit.path)
        .expect("analyze file")
        .expect("file is not skipped");
    AnalyzedFile {
        unit,
        info,
        bracket: None,
    }
}

/// Builds the units of photos that share one stem-form sidecar.
fn shared_units(analyzer: &Analyzer, photos: &[&Path], sidecar: &Path) -> Vec<AnalyzedFile> {
    let shared = Arc::new(SharedSidecar {
        sidecar: Sidecar::new(sidecar.to_path_buf(), SidecarForm::Stem),
        owners: photos.iter().map(|photo| photo.to_path_buf()).collect(),
    });
    photos
        .iter()
        .map(|photo| {
            let mut file = SourceFile::new(photo.to_path_buf());
            file.shared.push(Arc::clone(&shared));
            analyzed(analyzer, file)
        })
        .collect()
}

fn plan_of(analyzer: &Analyzer, units: Vec<AnalyzedFile>) -> Plan {
    Planner::batch(analyzer).plan(units)
}

fn target_name(entry: &PlanEntry) -> String {
    entry
        .target
        .file_name()
        .expect("target name")
        .to_string_lossy()
        .to_string()
}

fn names(plan: &Plan) -> Vec<String> {
    plan.entries().into_iter().map(target_name).collect()
}

#[test]
fn sidecar_follows_the_owner_target() {
    let dir = TempDir::new("sidecar_target");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(
            &analyzer,
            &photo,
            &[
                (SIDECAR, SidecarForm::FullName),
                ("20240101_120000_photo.xmp", SidecarForm::Stem),
            ],
        )],
    );

    assert!(
        plan.errors.is_empty(),
        "unexpected errors: {:?}",
        plan.errors
    );
    assert_eq!(
        names(&plan),
        vec![
            PHOTO_TARGET,
            "20240101-120000_photo.CR2.xmp",
            "20240101-120000_photo.xmp",
        ]
    );
    assert_eq!(plan.units.len(), 1);
    assert!(plan
        .entries()
        .iter()
        .all(|entry| entry.kind == PlanKind::Action));
}

#[test]
fn sidecar_takes_the_duplicate_number_of_its_photo() {
    let dir = TempDir::new("sidecar_dup_follow");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"other raw");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert!(
        plan.errors.is_empty(),
        "unexpected errors: {:?}",
        plan.errors
    );
    assert_eq!(
        names(&plan),
        vec![
            "20240101-120000_photo-1.CR2",
            "20240101-120000_photo-1.CR2.xmp",
        ]
    );
}

#[test]
fn identical_sidecar_target_is_dropped() {
    let dir = TempDir::new("sidecar_identical");
    let out = dir.path().join("out");
    write(&out.join(format!("{PHOTO_TARGET}.xmp")), b"same edits");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    write(&photo.with_file_name(SIDECAR), b"same edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert!(
        plan.errors.is_empty(),
        "unexpected errors: {:?}",
        plan.errors
    );
    let entries = plan.entries();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[1].kind, PlanKind::DropDuplicate);
    assert_eq!(target_name(entries[1]), format!("{PHOTO_TARGET}.xmp"));
}

#[test]
fn a_taken_sidecar_target_moves_the_photo_to_the_next_number() {
    let dir = TempDir::new("sidecar_taken_next_number");
    let out = dir.path().join("out");
    // A sidecar without its photo sits at the plain target.
    write(&out.join(format!("{PHOTO_TARGET}.xmp")), b"other edits");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    write(&photo.with_file_name(SIDECAR), b"new edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert!(
        plan.errors.is_empty(),
        "unexpected errors: {:?}",
        plan.errors
    );
    assert_eq!(
        names(&plan),
        vec![
            "20240101-120000_photo-1.CR2",
            "20240101-120000_photo-1.CR2.xmp",
        ]
    );
}

#[test]
fn a_taken_sidecar_target_without_dup_leaves_the_sidecar_in_place() {
    let dir = TempDir::new("sidecar_taken_no_dup");
    let out = dir.path().join("out");
    write(&out.join(format!("{PHOTO_TARGET}.xmp")), b"other edits");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"new edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert_eq!(names(&plan), vec![PHOTO_TARGET]);
    assert_eq!(plan.errors.len(), 1);
    assert_eq!(plan.errors[0].0, sidecar);
}

#[test]
fn a_different_sidecar_of_a_duplicate_photo_is_left_in_place() {
    let dir = TempDir::new("sidecar_conflicting_edit");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"raw");
    write(&out.join(format!("{PHOTO_TARGET}.xmp")), b"old edits");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"new edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    // The photo is not copied a second time to keep the new edits.
    let entries = plan.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].kind, PlanKind::DropDuplicate);
    assert_eq!(target_name(entries[0]), PHOTO_TARGET);
    assert_eq!(plan.errors.len(), 1);
    assert_eq!(plan.errors[0].0, sidecar);
    assert!(
        plan.errors[0].1.contains("same photo"),
        "message: {}",
        plan.errors[0].1
    );
}

#[test]
fn a_new_sidecar_of_a_duplicate_photo_joins_it() {
    let dir = TempDir::new("sidecar_joins_duplicate");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"raw");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    write(&photo.with_file_name(SIDECAR), b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);
    let entries = plan.entries();
    assert_eq!(entries[0].kind, PlanKind::DropDuplicate);
    assert_eq!(entries[1].kind, PlanKind::Action);
    assert_eq!(target_name(entries[1]), format!("{PHOTO_TARGET}.xmp"));
}

#[test]
fn sidecar_of_an_unplanned_photo_is_reported() {
    let dir = TempDir::new("sidecar_unplanned");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"other raw");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);

    // The format string has no {dup}, so the photo cannot be planned.
    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );

    assert!(plan.units.is_empty());
    assert_eq!(plan.errors.len(), 2);
    assert!(plan.errors.iter().any(|(path, _)| *path == photo));
    assert!(plan.errors.iter().any(|(path, _)| *path == sidecar));
}

#[test]
fn sidecar_target_keeps_the_form_of_the_source() {
    let dir = TempDir::new("sidecar_form");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(
            &analyzer,
            &photo,
            &[("20240101_120000_photo.xmp", SidecarForm::Stem)],
        )],
    );

    assert_eq!(names(&plan), vec!["photo.CR2", "photo.xmp"]);
}

#[test]
fn a_shared_sidecar_follows_photos_with_the_same_stem() {
    let dir = TempDir::new("sidecar_shared");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let raw = dir.path().join("20240101_120000_photo.CR2");
    let jpeg = dir.path().join("20240101_120000_photo.jpg");
    let sidecar = dir.path().join("20240101_120000_photo.xmp");
    write(&raw, b"raw");
    write(&jpeg, b"jpeg");
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(&analyzer, shared_units(&analyzer, &[&raw, &jpeg], &sidecar));

    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);
    assert_eq!(
        names(&plan),
        vec![
            "20240101-120000_photo.CR2",
            "20240101-120000_photo.jpg",
            "20240101-120000_photo.xmp",
        ]
    );
    // The sidecar rides with the photo that was placed last.
    assert_eq!(plan.units[1].entries.len(), 2);
}

#[test]
fn a_shared_sidecar_stays_when_the_stems_of_its_photos_differ() {
    let dir = TempDir::new("sidecar_shared_conflict");
    let out = dir.path().join("out");
    // Only the JPEG target is taken, so the JPEG gets another number.
    write(&out.join("20240101-120000_photo.jpg"), b"other jpeg");
    let raw = dir.path().join("20240101_120000_photo.CR2");
    let jpeg = dir.path().join("20240101_120000_photo.jpg");
    let sidecar = dir.path().join("20240101_120000_photo.xmp");
    write(&raw, b"raw");
    write(&jpeg, b"jpeg");
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(&analyzer, shared_units(&analyzer, &[&raw, &jpeg], &sidecar));

    assert_eq!(
        names(&plan),
        vec!["20240101-120000_photo.CR2", "20240101-120000_photo-1.jpg"]
    );
    assert_eq!(plan.errors.len(), 1);
    assert_eq!(plan.errors[0].0, sidecar);
}

#[test]
fn a_shared_sidecar_stays_when_one_photo_is_missing() {
    let dir = TempDir::new("sidecar_shared_missing");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let raw = dir.path().join("20240101_120000_photo.CR2");
    let jpeg = dir.path().join("20240101_120000_photo.jpg");
    let sidecar = dir.path().join("20240101_120000_photo.xmp");
    write(&raw, b"raw");
    write(&jpeg, b"jpeg");
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}{-:dup}.{ext}",
    );
    let mut units = shared_units(&analyzer, &[&raw, &jpeg], &sidecar);
    // The JPEG failed in the analysis and never reaches the plan.
    units.pop();
    let plan = plan_of(&analyzer, units);

    assert_eq!(names(&plan), vec!["20240101-120000_photo.CR2"]);
    assert_eq!(plan.errors.len(), 1);
    assert_eq!(plan.errors[0].0, sidecar);
}

#[test]
fn a_sidecar_is_not_moved_when_its_photo_fails() {
    let dir = TempDir::new("sidecar_photo_fails");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Move),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );
    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);

    // Another process takes the photo target after the plan was made.
    write(&out.join(PHOTO_TARGET), b"other raw");

    analyzer
        .execute_unit(&plan.units[0])
        .expect_err("the photo must fail");
    assert!(photo.exists());
    assert!(sidecar.exists(), "the sidecar must stay with its photo");
    assert!(!out.join(format!("{PHOTO_TARGET}.xmp")).exists());
}

#[test]
fn a_moved_unit_leaves_nothing_behind() {
    let dir = TempDir::new("sidecar_move");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Move),
        "{date}_{name}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );
    analyzer
        .execute_unit(&plan.units[0])
        .expect("execute the unit");

    assert!(!photo.exists());
    assert!(!sidecar.exists());
    assert_eq!(fs::read(out.join(PHOTO_TARGET)).unwrap(), b"raw");
    assert_eq!(
        fs::read(out.join(format!("{PHOTO_TARGET}.xmp"))).unwrap(),
        b"edits"
    );
}

#[test]
fn a_sidecar_follows_the_bracketed_name_of_its_photo() {
    let dir = TempDir::new("sidecar_bracketed");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");

    let mut settings = settings(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{date}_{name}.{ext}",
    );
    settings.bracketed_file_format = Some("{bracket?group}/{bracket?seq}_{name}.{ext}".to_string());
    let analyzer = build(settings);

    let mut file = unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)]);
    file.bracket = Some(BracketInfo {
        sequence_number: 2,
        first: dir.path().join("20240101_120000_first.CR2"),
        last: dir.path().join("20240101_120000_last.CR2"),
        sequence_length: 3,
        group_index: 1,
        analysis_first: None,
        analysis_last: None,
    });
    let plan = plan_of(&analyzer, vec![file]);

    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);
    let targets = plan
        .entries()
        .into_iter()
        .map(|entry| entry.target.strip_prefix(&out).unwrap().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(
        targets,
        vec![
            Path::new("1").join("2_photo.CR2"),
            Path::new("1").join("2_photo.CR2.xmp"),
        ]
    );
}

#[test]
fn moving_a_duplicate_photo_moves_its_new_sidecar() {
    let dir = TempDir::new("sidecar_move_duplicate");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"raw");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Move),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );
    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);
    analyzer
        .execute_unit(&plan.units[0])
        .expect("execute the unit");

    // The duplicate source is removed, the sidecar joins the existing photo.
    assert!(!photo.exists());
    assert!(!sidecar.exists());
    assert_eq!(
        fs::read(out.join(format!("{PHOTO_TARGET}.xmp"))).unwrap(),
        b"edits"
    );
    assert!(!out.join("20240101-120000_photo-1.CR2").exists());
}

#[test]
fn moving_a_duplicate_photo_keeps_a_conflicting_sidecar_in_the_source() {
    let dir = TempDir::new("sidecar_move_conflict");
    let out = dir.path().join("out");
    write(&out.join(PHOTO_TARGET), b"raw");
    write(&out.join(format!("{PHOTO_TARGET}.xmp")), b"old edits");
    let photo = dir.path().join(PHOTO);
    write(&photo, b"raw");
    let sidecar = photo.with_file_name(SIDECAR);
    write(&sidecar, b"new edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Move),
        "{date}_{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![unit(&analyzer, &photo, &[(SIDECAR, SidecarForm::FullName)])],
    );
    assert_eq!(plan.errors.len(), 1);
    analyzer
        .execute_unit(&plan.units[0])
        .expect("execute the unit");

    // The photo is a duplicate and goes away. Neither edit is lost.
    assert!(!photo.exists());
    assert_eq!(fs::read(&sidecar).unwrap(), b"new edits");
    assert_eq!(
        fs::read(out.join(format!("{PHOTO_TARGET}.xmp"))).unwrap(),
        b"old edits"
    );
}

#[test]
fn stem_sidecars_from_two_source_directories_do_not_collide() {
    let dir = TempDir::new("sidecar_two_sources");
    let out = dir.path().join("out");
    fs::create_dir_all(&out).unwrap();
    let raw = dir.path().join("a/20240101_120000_photo.CR2");
    let raw_edits = dir.path().join("a/20240101_120000_photo.xmp");
    let jpeg = dir.path().join("b/20240101_120000_photo.jpg");
    let jpeg_edits = dir.path().join("b/20240101_120000_photo.xmp");
    write(&raw, b"raw");
    write(&raw_edits, b"raw edits");
    write(&jpeg, b"jpeg");
    write(&jpeg_edits, b"jpeg edits");

    let analyzer = analyzer(
        &out,
        ActionMode::Execute(ActualAction::Copy),
        "{name}{-:dup}.{ext}",
    );
    let plan = plan_of(
        &analyzer,
        vec![
            unit(
                &analyzer,
                &raw,
                &[("20240101_120000_photo.xmp", SidecarForm::Stem)],
            ),
            unit(
                &analyzer,
                &jpeg,
                &[("20240101_120000_photo.xmp", SidecarForm::Stem)],
            ),
        ],
    );

    assert!(plan.errors.is_empty(), "errors: {:?}", plan.errors);
    // The JPEG would get the free name photo.jpg, but its sidecar target
    // photo.xmp belongs to the RAW file, so both move to the next number.
    assert_eq!(
        names(&plan),
        vec!["photo.CR2", "photo.xmp", "photo-1.jpg", "photo-1.xmp"]
    );
}
