//! Helpers for the legacy JSONL branch-binding fixture.
pub use sawyer_tools::env::*;
#[cfg(test)]
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(test)]
#[derive(Default)]
pub(crate) struct MemorySessionLeases(Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>);
#[cfg(test)]
impl MemorySessionLeases {
    pub(crate) fn acquire(&self, path: &Path) -> Result<Box<dyn SessionLease>, EnvError> {
        if !self.0.lock().unwrap().insert(path.into()) {
            return Err(EnvError::other("session is open in another writer"));
        }
        Ok(Box::new(MemorySessionLease {
            paths: self.0.clone(),
            path: path.into(),
        }))
    }
}
#[cfg(test)]
struct MemorySessionLease {
    paths: Arc<std::sync::Mutex<std::collections::HashSet<PathBuf>>>,
    path: PathBuf,
}
#[cfg(test)]
impl SessionLease for MemorySessionLease {}
#[cfg(test)]
impl Drop for MemorySessionLease {
    fn drop(&mut self) {
        self.paths.lock().unwrap().remove(&self.path);
    }
}
