use super::*;
use std::fs;

#[test]
fn linked_worktree_resolves_shared_refs_and_its_own_head_and_index() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("main");
    let linked = root.path().join("linked");
    let common = dot_git(&repo);
    let work = common.join("worktrees/linked");
    let oid = "0123456789abcdef0123456789abcdef01234567";
    fs::create_dir_all(common.join("refs/heads")).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir(&linked).unwrap();
    fs::write(dot_git(&linked), format!("gitdir: {}\n", work.display())).unwrap();
    fs::write(work.join("commondir"), "../..\n").unwrap();
    fs::write(work.join("HEAD"), "ref: refs/heads/side\n").unwrap();
    fs::write(common.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(common.join("refs/heads/side"), oid).unwrap();

    assert_eq!(head_label(&linked).as_deref(), Some("side"));
    assert_eq!(head_oid(&linked).as_deref(), Some(oid));
    assert_eq!(head_oid(&repo), None); // Unborn main branch.
    assert!(has_dot_git_above(&linked.join("nested")));
    assert_eq!(index_stamp(&linked), IndexStamp::Absent);
    fs::write(work.join("index"), "worktree index").unwrap();
    assert_eq!(
        index_stamp(&linked),
        IndexStamp::Present(FileStamp::of(&work.join("index")).unwrap())
    );
    assert_eq!(index_stamp(&repo), IndexStamp::Absent);

    fs::remove_file(common.join("refs/heads/side")).unwrap();
    fs::write(
        common.join("packed-refs"),
        format!("{oid} refs/heads/side\n"),
    )
    .unwrap();
    assert_eq!(loose_ref_oid(&linked, "refs/heads/side"), None);
    assert_eq!(head_oid(&linked).as_deref(), Some(oid));
    fs::write(work.join("HEAD"), oid).unwrap();
    assert_eq!(head_branch(&linked), HeadBranch::Detached);
    assert_eq!(head_label(&linked).as_deref(), Some("detached@0123456"));
    assert_eq!(head_oid(&linked).as_deref(), Some(oid));
}

#[test]
fn pointer_target_and_root_decline_odd_input() {
    let tmp = tempfile::tempdir().expect("tmp");
    let file = tmp.path().join("dotgit");
    std::fs::write(&file, "gitdir:   \n").expect("write");
    assert_eq!(pointer_target(&file), None);
    std::fs::write(&file, "not a pointer\n").expect("write");
    assert_eq!(pointer_target(&file), None);
    std::fs::write(&file, "gitdir: ../x/y\nmore\n").expect("write");
    assert_eq!(pointer_target(&file), Some(PathBuf::from("../x/y")));
    assert_eq!(root_of_common_dir(Path::new("/a/repo.git")), None);
    assert_eq!(
        root_of_common_dir(Path::new("/a/repo/.git")),
        Some(PathBuf::from("/a/repo"))
    );
}

#[test]
fn pointer_line_keeps_an_empty_path_and_trims_the_rest() {
    assert_eq!(pointer_line("gitdir: /a/b\nmore\n"), Some("/a/b"));
    assert_eq!(pointer_line("  gitdir:  rel/x  \r\n"), Some("rel/x"));
    assert_eq!(pointer_line("gitdir:\n"), Some(""));
    assert_eq!(pointer_line("ref: x\n"), None);
    assert_eq!(pointer_line(""), None);
}
