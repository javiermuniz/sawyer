//! Git state read from the file system, with no `git` process. The pollers
//! use these reads as cheap change gates in front of the git calls they
//! guard. A read that meets anything unusual gives `None`, and the caller
//! then runs git as before.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(feature = "test-support")]
pub mod fixture;

/// The name of the git entry at the top of a work tree: a folder in a main
/// checkout, a `gitdir:` file in a linked worktree.
pub const DOT_GIT: &str = ".git";

/// The `.git` entry of the folder `dir`.
pub fn dot_git(dir: &Path) -> PathBuf {
    dir.join(DOT_GIT)
}

/// The git directory of the worktree at `worktree`. In a main checkout
/// `.git` is that directory. In a linked worktree `.git` is a file that
/// reads `gitdir: <path>`, and the path names the worktree's own directory
/// under the main repository's `.git/worktrees/`. `None` when `worktree`
/// is not the top of a work tree, for example a subdirectory.
pub fn worktree_gitdir(worktree: &Path) -> Option<PathBuf> {
    let dot_git = worktree.join(DOT_GIT);
    let meta = std::fs::metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(dot_git);
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let dir = worktree.join(target);
    dir.is_dir().then_some(dir)
}

/// The size and modification time of one file, compared as a change
/// stamp. Two reads that give the same stamp mean the file most likely did
/// not change between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileStamp {
    modified: SystemTime,
    len: u64,
}

impl FileStamp {
    /// The stamp of `path`. `None` when the file is absent or its time
    /// cannot be read.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok()?,
            len: meta.len(),
        })
    }
}

/// Index file state of a worktree, used as a cheap gate before `git status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexStamp {
    /// The index file exists with this size and modification stamp.
    Present(FileStamp),
    /// The gitdir exists, but no index file exists yet.
    Absent,
    /// The gitdir was not found, so no gate applies.
    Unknown,
}

impl IndexStamp {
    /// Return true if the gitdir was found and the index state can gate a cache.
    pub fn is_known(self) -> bool {
        !matches!(self, Self::Unknown)
    }
}

/// Read the stamp of a worktree index file without running git.
pub fn index_stamp(worktree: &Path) -> IndexStamp {
    let Some(gitdir) = worktree_gitdir(worktree) else {
        return IndexStamp::Unknown;
    };
    match FileStamp::of(&gitdir.join("index")) {
        Some(stamp) => IndexStamp::Present(stamp),
        None => IndexStamp::Absent,
    }
}

/// The directory a linked worktree shares with its main checkout: the
/// path in `<gitdir>/commondir`, relative to the gitdir. A main checkout
/// has no such file, and its gitdir is the common directory.
pub fn common_dir(gitdir: &Path) -> PathBuf {
    match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(text) if !text.trim().is_empty() => gitdir.join(text.trim()),
        _ => gitdir.to_path_buf(),
    }
}

/// The commit `HEAD` names in the worktree at `worktree`, read from its
/// gitdir with no git process. Covers a detached `HEAD`, and a `HEAD` on a
/// branch whose ref is a loose file or a line in `packed-refs`. `None` for
/// everything else, and the caller then asks git: an unborn branch, a
/// symbolic ref chain, the reftable format, or a SHA-256 repository.
pub fn head_oid(worktree: &Path) -> Option<String> {
    let gitdir = worktree_gitdir(worktree)?;
    let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let head = head.trim_end();
    let Some(target) = head.strip_prefix("ref:") else {
        return sha1_hex(head);
    };
    let target = target.trim();
    // Branches live in the common directory. Other refs, and a name that
    // could leave the refs folder, go to git.
    if !target.starts_with("refs/heads/")
        || target
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let common = common_dir(&gitdir);
    match std::fs::read_to_string(common.join(target)) {
        Ok(text) => sha1_hex(text.trim_end()),
        // Git looks in `packed-refs` only when the loose file is absent.
        // Any other error (a folder with that name, no permission) goes to
        // git.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => packed_ref_oid(&common, target),
        Err(_) => None,
    }
}

/// What `HEAD` names in a worktree, read from its gitdir without running git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadBranch {
    /// `HEAD` points to `refs/heads/<name>`.
    Branch(String),
    /// `HEAD` holds a detached SHA-1 commit id.
    Detached,
    /// The read failed, or `HEAD` names a ref outside `refs/heads/`.
    Unknown,
}

/// Read the branch or detached state of `HEAD` in `worktree` without running git.
pub fn head_branch(worktree: &Path) -> HeadBranch {
    let Some(gitdir) = worktree_gitdir(worktree) else {
        return HeadBranch::Unknown;
    };
    let Ok(head) = std::fs::read_to_string(gitdir.join("HEAD")) else {
        return HeadBranch::Unknown;
    };
    let head = head.trim_end();
    match head.strip_prefix("ref:") {
        Some(target) => match target.trim().strip_prefix("refs/heads/") {
            Some(branch) if !branch.is_empty() => HeadBranch::Branch(branch.to_string()),
            _ => HeadBranch::Unknown,
        },
        None => {
            if sha1_hex(head).is_some() {
                HeadBranch::Detached
            } else {
                HeadBranch::Unknown
            }
        }
    }
}

/// The commit id of `full_ref` in `<common>/packed-refs`. `None` when the
/// file or the line is absent, or when the repository uses reftable. Git
/// writes this file whole and renames it into place, so one read sees one
/// version of it.
pub fn packed_ref_oid(common: &Path, full_ref: &str) -> Option<String> {
    if common.join("reftable").exists() {
        return None;
    }
    let text = std::fs::read_to_string(common.join("packed-refs")).ok()?;
    packed_ref_lookup(&text, full_ref)
}

/// The commit id of `full_ref` in the text of a `packed-refs` file. Each
/// ref line is `<oid> <name>`. Comment lines start with `#`, and the
/// peeled id of a tag starts with `^`. Neither one has a match.
fn packed_ref_lookup(text: &str, full_ref: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (oid, name) = line.split_once(' ')?;
        (name == full_ref).then(|| sha1_hex(oid)).flatten()
    })
}

/// `text` when it is a full SHA-1 commit id in lowercase hex.
fn sha1_hex(text: &str) -> Option<String> {
    (text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| text.to_string())
}

/// The common directory of the worktree at `worktree`, and a stamp of its
/// ref state: the folders under `refs/`, `packed-refs`, and the config
/// files. A loose ref write creates a lock file and renames it over the ref
/// in the same folder, and a delete removes the file, so each moves that
/// folder's modification time. A pack rewrites `packed-refs`, and
/// `git config` rewrites the config. `None` for the reftable format, and
/// when the gitdir is not found: the caller then reads the refs every time.
///
/// A file system with a coarse clock (one second on HFS+) can miss a second
/// change inside the same tick, so a cache keyed by this stamp also keeps a
/// short time to live.
pub fn ref_stamp(worktree: &Path) -> Option<(PathBuf, u64)> {
    stamp_of(worktree, "refs", true)
}

/// [`ref_stamp`] over `refs/remotes` and `packed-refs` only. A local commit
/// leaves it as it was, so an answer that reads the remote-tracking refs
/// alone survives the commits of every other worktree.
pub fn remote_ref_stamp(worktree: &Path) -> Option<(PathBuf, u64)> {
    stamp_of(worktree, "refs/remotes", false)
}

fn stamp_of(worktree: &Path, refs: &str, config: bool) -> Option<(PathBuf, u64)> {
    use std::hash::{Hash, Hasher};
    let gitdir = worktree_gitdir(worktree)?;
    let common = common_dir(&gitdir);
    if common.join("reftable").exists() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    FileStamp::of(&common.join("packed-refs")).hash(&mut hasher);
    if config {
        FileStamp::of(&common.join("config")).hash(&mut hasher);
        FileStamp::of(&gitdir.join("config.worktree")).hash(&mut hasher);
    }
    let root = common.join(refs);
    if !root.is_dir() {
        // No remote-tracking refs yet: the first fetch creates the folder.
        return Some((common, hasher.finish()));
    }
    let mut pending = vec![root];
    while let Some(dir) = pending.pop() {
        let modified = std::fs::metadata(&dir).ok()?.modified().ok()?;
        (&dir, modified).hash(&mut hasher);
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push(entry.path());
            }
        }
    }
    Some((common, hasher.finish()))
}

/// What `refs/remotes/origin/HEAD` points to, read from the common
/// directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginHead {
    /// A symbolic ref to `refs/remotes/origin/<name>`.
    Branch(String),
    /// No symbolic ref: no file, or a file with a plain id.
    Absent,
    /// Anything else (another target, the reftable format, no gitdir).
    /// The caller asks git.
    Unknown,
}

/// Read `refs/remotes/origin/HEAD`. Packed refs never hold a symbolic ref,
/// so with the files backend an absent loose file means there is none.
pub fn origin_head(worktree: &Path) -> OriginHead {
    let Some(gitdir) = worktree_gitdir(worktree) else {
        return OriginHead::Unknown;
    };
    let common = common_dir(&gitdir);
    if common.join("reftable").exists() {
        return OriginHead::Unknown;
    }
    let text = match std::fs::read_to_string(common.join("refs/remotes/origin/HEAD")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return OriginHead::Absent,
        Err(_) => return OriginHead::Unknown,
    };
    let Some(target) = text.trim_end().strip_prefix("ref:") else {
        return OriginHead::Absent;
    };
    match target.trim().strip_prefix("refs/remotes/origin/") {
        Some(name) if !name.is_empty() => OriginHead::Branch(name.to_string()),
        _ => OriginHead::Unknown,
    }
}

/// The commit id a loose ref file holds. `None` for a packed ref, a
/// symbolic ref, or a name outside `refs/`.
pub fn loose_ref_oid(worktree: &Path, full_ref: &str) -> Option<String> {
    if !full_ref.starts_with("refs/")
        || full_ref
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return None;
    }
    let common = common_dir(&worktree_gitdir(worktree)?);
    let text = std::fs::read_to_string(common.join(full_ref)).ok()?;
    sha1_hex(text.trim_end())
}

/// The path after `gitdir:` on the first line of the `.git` file
/// `dot_git_file`, trimmed. The path is as written: it is not joined to the
/// folder of the file. `None` when the file cannot be read, has no
/// `gitdir:` line, or names an empty path.
pub fn pointer_target(dot_git_file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git_file).ok()?;
    let target = pointer_line(&text)?;
    (!target.is_empty()).then(|| PathBuf::from(target))
}

/// The path after `gitdir:` on the first line of `text`, the contents of a
/// `.git` file, trimmed. It can be empty. `None` when the first line has no
/// `gitdir:` prefix. A caller that must check and copy the same bytes reads
/// the file once and parses it here.
pub fn pointer_line(text: &str) -> Option<&str> {
    Some(text.lines().next()?.trim().strip_prefix("gitdir:")?.trim())
}

/// The path in `<gitdir>/commondir`, joined to `gitdir`. `None` when the
/// file is absent or empty, as in a main checkout.
pub fn commondir_of(gitdir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| gitdir.join(line))
}

/// The main checkout that owns the common directory `common`: its parent,
/// when its file name is `.git`. `None` for a bare repository or another
/// layout.
pub fn root_of_common_dir(common: &Path) -> Option<PathBuf> {
    if common.file_name()? != DOT_GIT {
        return None;
    }
    common.parent().map(Path::to_path_buf)
}

/// A short label for `HEAD` in `cwd`, read from `.git/HEAD` with no git
/// process: the branch name, or `detached@<first 7 chars>` on a detached
/// `HEAD`. When `.git` is a `gitdir:` file, the `HEAD` in the folder it
/// names is read; the path is used as written, not joined to `cwd`. `None`
/// when `cwd` is empty, is not the top of a work tree, or the read fails.
pub fn head_label(cwd: &Path) -> Option<String> {
    if cwd.as_os_str().is_empty() {
        return None;
    }
    let dot_git = cwd.join(DOT_GIT);
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        // ".git" is a file: "gitdir: <path>", and its HEAD is <path>/HEAD.
        let contents = std::fs::read_to_string(&dot_git).ok()?;
        let dir = contents.trim().strip_prefix("gitdir:")?.trim();
        Path::new(dir).join("HEAD")
    } else {
        return None;
    };
    let head = std::fs::read_to_string(head_path).ok()?;
    let head = head.trim();
    if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
        Some(branch.to_string())
    } else if head.len() >= 7 {
        Some(format!("detached@{}", head.get(..7)?))
    } else {
        None
    }
}

/// Whether `cwd` or a folder above it has a `.git` entry (a folder, or the
/// file of a linked worktree). A cheap check that starts no git process.
pub fn has_dot_git_above(cwd: &Path) -> bool {
    cwd.ancestors().any(|dir| dir.join(DOT_GIT).exists())
}

#[cfg(test)]
mod packed_refs_props;
#[cfg(test)]
mod platform_tests;
