//! Temporary read-only check for RPC and interactive while they still use
//! JSONL. Selection is repeated for the actual path before opening a writer.
use crate::session::SessionMode;
use sawyer_runtime_session::{
    discovery::{self, DiscoveryError, Source},
    location,
    runtime_profile::SawyerProfile,
};
use std::path::{Path, PathBuf};

pub(super) const SHARED_SESSION: &str =
    "this session uses the shared runtime and cannot be opened in this mode yet. Use print or JSON mode.";

pub(super) struct LegacyGuard<'a> {
    root: &'a Path,
    cwd: &'a Path,
    folder: PathBuf,
}

impl<'a> LegacyGuard<'a> {
    pub(super) fn new(root: &'a Path, cwd: &'a Path) -> Self {
        Self {
            root,
            cwd,
            folder: location::cwd_segment(cwd).into(),
        }
    }

    pub(super) fn selection(&self, mode: &SessionMode) -> Result<(), String> {
        let profile = SawyerProfile::new(String::new(), Default::default());
        let shared = match mode {
            SessionMode::New | SessionMode::Ephemeral => return Ok(()),
            SessionMode::Resume(id) => discovery::image_present(&self.root.join(&self.folder), id),
            SessionMode::Continue => discovery::newest(self.root, &self.folder, &profile)
                .map(|r| r.selection.is_some_and(|s| s.source == Source::Canonical)),
            SessionMode::Open(spec) => {
                if spec.contains(['/', '\\'])
                    || spec.ends_with(".jsonl")
                    || spec.ends_with(".session")
                {
                    let path = self.cwd.join(spec);
                    return self.path(&path);
                }
                match discovery::resolve_spec(self.root, &self.folder, self.cwd, spec, &profile) {
                    Ok(r) => Ok(r.selection.source == Source::Canonical),
                    Err(DiscoveryError::NotFound(_)) => Ok(false),
                    Err(e) => Err(e),
                }
            }
        };
        refuse_shared(shared)
    }

    pub(super) fn path(&self, path: &Path) -> Result<(), String> {
        refuse_shared(discovery::legacy_path_has_image(
            self.root,
            &self.folder,
            path,
        ))
    }
}

fn refuse_shared(observed: Result<bool, DiscoveryError>) -> Result<(), String> {
    match observed {
        Ok(false) => Ok(()),
        Ok(true) => Err(SHARED_SESSION.into()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod platform_tests {
    use super::*;
    use std::fs;

    #[test]
    fn observation_does_not_provision_an_absent_session_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("absent");
        let cwd = temp.path().join("work");
        let guard = LegacyGuard::new(&root, &cwd);
        for mode in [
            SessionMode::New,
            SessionMode::Ephemeral,
            SessionMode::Continue,
            SessionMode::Resume("fresh".into()),
            SessionMode::Open("prefix".into()),
        ] {
            guard.selection(&mode).unwrap();
        }
        guard.path(&cwd.join("missing.jsonl")).unwrap();
        assert!(!root.exists());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }

    #[test]
    fn invalid_store_directory_refuses_an_authority_check() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let guard = LegacyGuard::new(root, Path::new("/work"));
        let folder = root.join(&guard.folder);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(".runtime"), b"not a directory").unwrap();
        assert!(guard.selection(&SessionMode::Resume("id".into())).is_err());
        assert!(guard.selection(&SessionMode::Continue).is_err());
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn picker_rechecks_a_legacy_row_after_its_header_id_acquires_a_canonical_name() {
        use crate::session::{list_sessions, open_selected};
        use sawyer_tools::NativeEnv;
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("project");
        let env = std::sync::Arc::new(NativeEnv::new(&cwd));
        let guard = LegacyGuard::new(root.path(), &cwd);
        let dir = root.path().join(&guard.folder);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stamp_other.jsonl");
        let header = b"{\"type\":\"session\",\"version\":3,\"id\":\"actual\",\"timestamp\":\"now\",\"cwd\":\".\"}\n";
        fs::write(&path, header).unwrap();
        let entries = list_sessions(env.clone(), &cwd, root.path()).await;
        assert_eq!(entries.len(), 1);
        let image = location::image_path(&dir, "actual");
        fs::create_dir(image.parent().unwrap()).unwrap();
        fs::write(&image, b"authority").unwrap();
        let result = open_selected(env, &entries[0].path, Some(&guard)).await;
        assert_eq!(result.err().as_deref(), Some(SHARED_SESSION));
        assert_eq!(fs::read(&path).unwrap(), header);
        assert_eq!(fs::read(image).unwrap(), b"authority");
        assert_eq!(fs::read_dir(dir).unwrap().count(), 2);
    }
}
