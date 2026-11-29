//! Tests for the file actions that are executed in the target directory.
//!
//! Only the symbolic link actions are covered here. A link stores a path, and
//! the tests check the stored path, because the path decides whether the link
//! stays valid when the tree is moved.
#![cfg(unix)]

use crate::action::{file_action, relative_path, ActionMode, ActualAction};
use crate::testutils::TempDir;
use std::fs;
use std::path::{Path, PathBuf};

/// Executes `action` from `source` to `target`.
fn execute(source: &Path, target: &Path, action: ActualAction) {
    file_action(source, target, &ActionMode::Execute(action), true).expect("the action failed");
}

/// A relative symlink stores the path of the source relative to the directory
/// of the link.
#[test]
fn relative_symlink_stores_path_relative_to_the_link_directory() {
    let dir = TempDir::new("relsym_target");
    let source = dir.create_file("src/a_20230102_101530.jpg");
    let target = dir.path().join("dst/IMG_20230102-101530-a.jpg");

    execute(&source, &target, ActualAction::RelativeSymlink);

    assert_eq!(
        fs::read_link(&target).expect("read the link"),
        PathBuf::from("../src/a_20230102_101530.jpg")
    );
    assert_eq!(
        fs::read_to_string(&target).expect("read through the link"),
        "x"
    );
}

/// A link between two directories of the same tree stays valid when the tree is
/// moved.
#[test]
fn relative_symlink_survives_moving_the_tree() {
    let dir = TempDir::new("relsym_move");
    let source = dir.create_file("P/src/a_20230102_101530.jpg");
    let target = dir.path().join("P/dst/IMG_20230102-101530-a.jpg");

    execute(&source, &target, ActualAction::RelativeSymlink);

    let moved = dir.path().join("P2");
    fs::rename(dir.path().join("P"), &moved).expect("move the tree");

    let link = moved.join("dst/IMG_20230102-101530-a.jpg");
    assert_eq!(
        fs::read_to_string(&link).expect("read through the link"),
        "x"
    );
}

/// A link in the directory of the source stores the file name only.
#[test]
fn relative_symlink_in_the_source_directory_stores_the_file_name() {
    let dir = TempDir::new("relsym_same_dir");
    let source = dir.create_file("a_20230102_101530.jpg");
    let target = dir.path().join("IMG_20230102-101530-a.jpg");

    execute(&source, &target, ActualAction::RelativeSymlink);

    assert_eq!(
        fs::read_link(&target).expect("read the link"),
        PathBuf::from("a_20230102_101530.jpg")
    );
}

/// A link to a source above the directory of the link stores one parent step
/// for each level.
#[test]
fn relative_symlink_to_a_source_above_the_link_directory() {
    let dir = TempDir::new("relsym_above");
    let source = dir.create_file("a.jpg");
    let target = dir.path().join("x/y/z/b.jpg");

    execute(&source, &target, ActualAction::RelativeSymlink);

    assert_eq!(
        fs::read_link(&target).expect("read the link"),
        PathBuf::from("../../../a.jpg")
    );
    assert_eq!(
        fs::read_to_string(&target).expect("read through the link"),
        "x"
    );
}

/// An absolute symlink stores the canonical path of the source.
#[test]
fn absolute_symlink_stores_the_absolute_path() {
    let dir = TempDir::new("abssym_target");
    let source = dir.create_file("src/a_20230102_101530.jpg");
    let target = dir.path().join("dst/IMG_20230102-101530-a.jpg");

    execute(&source, &target, ActualAction::AbsoluteSymlink);

    let link_target = fs::read_link(&target).expect("read the link");
    assert_eq!(
        link_target,
        source.canonicalize().expect("canonicalize the source")
    );
    assert!(link_target.is_absolute());
}

/// A link in a directory that is reached through a symbolic link is relative
/// to the real directory, because the kernel resolves the link from there.
#[test]
fn relative_symlink_in_a_linked_target_directory() {
    let dir = TempDir::new("relsym_linked_dir");
    let source = dir.create_file("photos/src/a.jpg");
    fs::create_dir_all(dir.path().join("storage/sorted")).expect("create the real directory");
    let alias = dir.symlink_dir(&dir.path().join("storage/sorted"), "photos/sorted");
    let target = alias.join("b.jpg");

    execute(&source, &target, ActualAction::RelativeSymlink);

    assert_eq!(
        fs::read_link(&target).expect("read the link"),
        PathBuf::from("../../photos/src/a.jpg")
    );
    assert_eq!(
        fs::read_to_string(&target).expect("read through the link"),
        "x"
    );
}

#[test]
fn relative_path_walks_up_to_the_common_directory() {
    assert_eq!(
        relative_path(Path::new("/p/dst/2024"), Path::new("/p/src/a.jpg")),
        Some(PathBuf::from("../../src/a.jpg"))
    );
    assert_eq!(
        relative_path(Path::new("/p"), Path::new("/p/src/a.jpg")),
        Some(PathBuf::from("src/a.jpg"))
    );
    assert_eq!(
        relative_path(Path::new("/"), Path::new("/a.jpg")),
        Some(PathBuf::from("a.jpg"))
    );
}

/// Paths that start differently have no relative path. On Windows this is the
/// case for two drives. On Unix every absolute path starts with the same root,
/// so the test uses a relative path for the other start.
#[test]
fn relative_path_without_a_common_root() {
    assert_eq!(
        relative_path(Path::new("/p/dst"), Path::new("p/src/a.jpg")),
        None
    );
}

/// A `..` in the directory cannot be walked back without the file system.
#[test]
fn relative_path_refuses_a_parent_step_in_the_directory() {
    assert_eq!(
        relative_path(Path::new("/p/dst/../x"), Path::new("/p/src/a.jpg")),
        None
    );
}

/// A path equal to the directory names no file below it, so there is no
/// relative path to it.
#[test]
fn relative_path_to_the_directory_itself() {
    assert_eq!(
        relative_path(Path::new("/p/dst"), Path::new("/p/dst")),
        None
    );
}

/// A relative link is relative to the directory where it is placed. A target
/// without a directory has no such place, and nothing is created.
#[test]
fn relative_symlink_without_a_directory_is_refused() {
    let dir = TempDir::new("relsym_no_dir");
    let source = dir.create_file("a.jpg");
    let target = Path::new("b_photo_sort_relsym_no_dir.jpg");

    file_action(
        &source,
        target,
        &ActionMode::Execute(ActualAction::RelativeSymlink),
        false,
    )
    .expect_err("a link without a directory must be refused");

    assert!(fs::symlink_metadata(target).is_err(), "no link was created");
}
