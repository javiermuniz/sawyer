//! The manager holds this lock from before checkout creation through finalization.
//! A process exit releases the lock even when it cannot run cleanup.
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) struct Checkout {
    pub(crate) path: PathBuf,
    _lease: same_file::Handle,
}

fn root() -> PathBuf {
    std::env::temp_dir().join("sawyer-child-checkouts")
}

impl Checkout {
    pub(super) fn reserve(id: &str) -> io::Result<Self> {
        let root = root();
        fs::create_dir_all(&root)?;
        let path = root.join(id);
        let lease = File::create_new(path.with_extension("lease"))?;
        lease.try_lock()?;
        let lease = same_file::Handle::from_file(lease)?;
        Ok(Self {
            path,
            _lease: lease,
        })
    }

    pub(super) fn claim_orphan(path: &Path) -> Option<Self> {
        // Only a lease created by this manager identifies a managed checkout.
        // Canonicalization also handles temp directory aliases on macOS.
        if path.extension().is_some()
            || path.parent()?.canonicalize().ok()? != root().canonicalize().ok()?
        {
            return None;
        }
        let lease = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.with_extension("lease"))
            .ok()?;
        Self::claim_marker(path, lease)
    }

    fn claim_marker(path: &Path, lease: File) -> Option<Self> {
        lease.try_lock().ok()?;
        // An earlier owner can finish between open and try_lock. An open handle
        // to its unlinked marker must never authorize removing a successor.
        let lease = same_file::Handle::from_file(lease).ok()?;
        if lease != same_file::Handle::from_path(path.with_extension("lease")).ok()? {
            return None;
        }
        Some(Self {
            path: path.to_owned(),
            _lease: lease,
        })
    }
}

impl Drop for Checkout {
    fn drop(&mut self) {
        // The marker stays with a dirty, locked or otherwise surviving checkout.
        if matches!(self.path.try_exists(), Ok(false)) {
            let _ = fs::remove_file(self.path.with_extension("lease"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_a_stale_marker_cannot_claim_a_reused_checkout_path() {
        let id = uuid::Uuid::new_v4().to_string();
        let first = Checkout::reserve(&id).expect("reserve first checkout");
        let path = first.path.clone();
        let old = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.with_extension("lease"))
            .expect("open before first release");
        drop(first);
        let second = Checkout::reserve(&id).expect("reserve successor");
        assert!(Checkout::claim_marker(&path, old).is_none());
        assert!(Checkout::claim_orphan(&path).is_none());
        drop(second);
    }
}
