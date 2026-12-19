/// A portable repository with one commit and its empty tree. The isolated
/// child runs the real worktree commands against this seed.
pub fn seed_repository(home: &std::path::Path) -> std::io::Result<()> {
    let repo = crate::dot_git(home);
    let heads = repo.join("refs/heads");
    std::fs::create_dir_all(&heads)?;
    std::fs::write(repo.join("HEAD"), "ref: refs/heads/main\n")?;
    const COMMIT: &str = "a198b6c691120058099135aecba81622cccaf92e";
    const TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    for (id, object) in [
        (
            COMMIT,
            include_bytes!("../fixtures/a198b6c691120058099135aecba81622cccaf92e").as_slice(),
        ),
        (
            TREE,
            include_bytes!("../fixtures/4b825dc642cb6eb9a060e54bf8d69288fbee4904").as_slice(),
        ),
    ] {
        let dir = repo.join("objects").join(&id[..2]);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join(&id[2..]), object)?;
    }
    std::fs::write(heads.join("main"), format!("{COMMIT}\n"))?;
    std::fs::write(
        repo.join("config"),
        "[user]\nname = Fixture\nemail = fixture@localhost\n[commit]\ngpgSign = false\n",
    )
}
