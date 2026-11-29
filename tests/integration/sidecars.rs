//! Tests that sort a photo with its sidecar through the binary.
#![cfg(feature = "binary")]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A temporary directory. It deletes itself on drop.
struct TempDir {
    root: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> TempDir {
        let root = std::env::temp_dir().join(format!(
            "photo_sort_sidecar_test_{}_{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp dir");
        TempDir { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    /// Creates a file with the given content and returns its path.
    fn file(&self, relative: &str, content: &[u8]) -> PathBuf {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&path, content).expect("write file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Runs the tool in dry-run mode over `source` and returns its output.
fn dry_run(source: &Path, target: &Path, extra: &[&str]) -> Output {
    let mut args = vec!["--move-mode", "copy", "--dry-run"];
    args.extend_from_slice(extra);
    run(source, target, &args)
}

/// Runs the tool over `source` and returns its output.
fn run(source: &Path, target: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_photo_sort"))
        .arg("--source-dir")
        .arg(source)
        .arg("--target-dir")
        .arg(target)
        .arg("--analysis-mode")
        .arg("only_name")
        .arg("--extensions")
        .arg("cr2")
        .arg("--sidecar-extensions")
        .arg("xmp")
        .arg("--file-format")
        .arg("{name}.{ext}")
        .arg("--time-zone")
        .arg("utc")
        .arg("--output-time-zone")
        .arg("utc")
        .args(extra)
        .output()
        .expect("run photo_sort")
}

/// Returns the plan lines without the source and target directory prefixes.
fn plan(output: &Output, source: &Path, target: &Path) -> Vec<String> {
    let stdout = String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8");

    let mut lines: Vec<String> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("[Copy] "))
        .map(|line| {
            let (from, to) = line.split_once(" -> ").expect("plan line with an arrow");
            let from = Path::new(from)
                .strip_prefix(source)
                .expect("source inside the source dir");
            let to = Path::new(to)
                .strip_prefix(target)
                .expect("target inside the target dir");
            format!("{} -> {}", from.display(), to.display())
        })
        .collect();
    lines.sort();
    lines
}

fn tree(name: &str) -> TempDir {
    let dir = TempDir::new(name);
    dir.file("20240101_120000_photo.CR2", b"raw");
    dir.file("20240101_120000_photo.CR2.xmp", b"edits");
    dir
}

#[test]
fn sidecar_is_planned_next_to_its_photo() {
    let dir = tree("plan");
    let target = TempDir::new("plan_target");

    let output = dry_run(dir.path(), target.path(), &[]);
    assert!(
        output.status.success(),
        "the dry run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(
        plan(&output, dir.path(), target.path()),
        vec![
            "20240101_120000_photo.CR2 -> photo.CR2",
            "20240101_120000_photo.CR2.xmp -> photo.CR2.xmp",
        ]
    );
}

#[test]
fn the_threaded_run_plans_the_same_sidecar() {
    let dir = tree("threads");
    let target = TempDir::new("threads_target");

    let output = dry_run(dir.path(), target.path(), &["--threads", "4"]);
    assert!(
        output.status.success(),
        "the dry run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(
        plan(&output, dir.path(), target.path()),
        vec![
            "20240101_120000_photo.CR2 -> photo.CR2",
            "20240101_120000_photo.CR2.xmp -> photo.CR2.xmp",
        ]
    );
}

#[test]
fn an_overlapping_extension_is_refused() {
    let dir = tree("overlap");
    let target = TempDir::new("overlap_target");

    let output = Command::new(env!("CARGO_BIN_EXE_photo_sort"))
        .arg("--source-dir")
        .arg(dir.path())
        .arg("--target-dir")
        .arg(target.path())
        .arg("--extensions")
        .arg("cr2,xmp")
        .arg("--sidecar-extensions")
        .arg("xmp")
        .arg("--dry-run")
        .output()
        .expect("run photo_sort");

    assert!(!output.status.success(), "the run must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("sidecar extension list"),
        "stderr: {stderr}"
    );
}

/// A RAW file and a JPEG of the same name share the stem-form sidecar.
fn shared_tree(name: &str) -> TempDir {
    let dir = TempDir::new(name);
    dir.file("20240101_120000_photo.CR2", b"raw");
    dir.file("20240101_120000_photo.jpg", b"jpeg");
    dir.file("20240101_120000_photo.xmp", b"edits");
    dir
}

#[test]
fn a_shared_sidecar_follows_raw_and_jpeg() {
    for (name, extra) in [
        ("shared_streaming", &["--extensions", "jpg"][..]),
        (
            "shared_threads",
            &["--extensions", "jpg", "--threads", "4"][..],
        ),
    ] {
        let dir = shared_tree(name);
        let target = TempDir::new(&format!("{name}_target"));

        let output = dry_run(dir.path(), target.path(), extra);
        assert!(
            output.status.success(),
            "the dry run failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        assert_eq!(
            plan(&output, dir.path(), target.path()),
            vec![
                "20240101_120000_photo.CR2 -> photo.CR2",
                "20240101_120000_photo.jpg -> photo.jpg",
                "20240101_120000_photo.xmp -> photo.xmp",
            ],
            "mode {name}"
        );
    }
}

/// The two ways to run the tool: one file at a time, and in threads.
const MODES: [(&str, &[&str]); 2] = [("streaming", &[]), ("threads", &["--threads", "4"])];

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn a_move_takes_photos_and_sidecars_to_the_target() {
    for (mode, threads) in MODES {
        let dir = TempDir::new(&format!("move_{mode}"));
        dir.file("20240101_120000_photo.CR2", b"raw");
        dir.file("20240101_120000_photo.CR2.xmp", b"edits");
        dir.file("20240101_120000_shot.CR2", b"shot raw");
        dir.file("20240101_120000_shot.jpg", b"shot jpeg");
        dir.file("20240101_120000_shot.xmp", b"shot edits");
        let target = TempDir::new(&format!("move_{mode}_target"));

        let mut args = vec!["--move-mode", "move", "--extensions", "jpg"];
        args.extend_from_slice(threads);
        let output = run(dir.path(), target.path(), &args);
        assert!(
            output.status.success(),
            "mode {mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        for (name, content) in [
            ("photo.CR2", &b"raw"[..]),
            ("photo.CR2.xmp", b"edits"),
            ("shot.CR2", b"shot raw"),
            ("shot.jpg", b"shot jpeg"),
            ("shot.xmp", b"shot edits"),
        ] {
            assert_eq!(
                fs::read(target.path().join(name)).ok().as_deref(),
                Some(content),
                "mode {mode}: target {name}"
            );
        }
        let left = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left, 0, "mode {mode}: the source must be empty");
    }
}

#[test]
fn a_shared_sidecar_of_an_unsorted_photo_is_reported() {
    for (mode, threads) in MODES {
        let dir = TempDir::new(&format!("unsorted_{mode}"));
        dir.file("20240101_120000_shot.CR2", b"shot raw");
        dir.file("20240101_120000_shot.jpg", b"shot jpeg");
        let edits = dir.file("20240101_120000_shot.xmp", b"shot edits");
        let target = TempDir::new(&format!("unsorted_{mode}_target"));
        // The format has no {dup}, so the JPEG cannot be placed.
        target.file("shot.jpg", b"other jpeg");

        let mut args = vec!["--move-mode", "move", "--extensions", "jpg"];
        args.extend_from_slice(threads);
        let output = run(dir.path(), target.path(), &args);

        assert!(edits.exists(), "mode {mode}: the sidecar stays");
        assert!(target.path().join("shot.CR2").exists(), "mode {mode}");
        assert!(!target.path().join("shot.xmp").exists(), "mode {mode}");
        assert!(
            stdout(&output).contains("not every photo that shares its name was sorted"),
            "mode {mode}: {}",
            stdout(&output)
        );
    }
}

#[test]
fn a_sidecar_without_a_photo_is_logged() {
    let dir = tree("orphan_log");
    dir.file("20240101_120000_other.CR2.xmp", b"edits");
    let target = TempDir::new("orphan_log_target");

    let output = dry_run(dir.path(), target.path(), &["--verbose"]);

    let log = stdout(&output);
    let line = log
        .lines()
        .find(|line| line.contains("has no photo of the same name"))
        .unwrap_or_else(|| panic!("no log line for the orphan: {log}"));
    assert!(
        line.contains("20240101_120000_other.CR2.xmp"),
        "line: {line}"
    );
    assert_eq!(
        log.matches("has no photo of the same name").count(),
        1,
        "only the orphan is logged: {log}"
    );
}

#[test]
fn a_name_that_differs_only_in_case_is_logged() {
    let dir = TempDir::new("case_log");
    let upper = dir.file("20240101_120000_photo.CR2", b"raw");
    let lower = dir.file("20240101_120000_photo.cr2", b"other raw");
    // A file system that ignores case holds the two names as one file.
    if upper.canonicalize().unwrap() == lower.canonicalize().unwrap() {
        return;
    }
    dir.file("20240101_120000_photo.CR2.xmp", b"edits");
    dir.file("20240101_120000_other.CR2", b"other");
    dir.file("20240101_120000_other.CR2.xmp", b"a");
    dir.file("20240101_120000_other.CR2.XMP", b"b");
    let target = TempDir::new("case_log_target");

    let output = dry_run(dir.path(), target.path(), &[]);
    let log = stdout(&output);

    assert!(
        log.contains("more than one file named 20240101_120000_photo.CR2"),
        "log: {log}"
    );
    assert!(
        log.contains("20240101_120000_other.CR2.xmp of 20240101_120000_other.CR2 is not sorted"),
        "log: {log}"
    );
    // Neither sidecar of the ambiguous names is planned.
    let planned = plan(&output, dir.path(), target.path());
    assert!(
        planned
            .iter()
            .all(|line| !line.contains(".xmp") && !line.contains(".XMP")),
        "plan: {planned:?}"
    );
}
