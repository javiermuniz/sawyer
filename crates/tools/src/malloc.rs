//! Process allocator setup for the host process of the tools.
//!
//! The setup is in this crate, not in the `sawyer` binary, because the whole
//! reads of [`crate::NativeEnv`] are what makes it necessary. Each program
//! that runs the tools in its own process can call it.

/// The fixed glibc mmap threshold, in bytes. An allocation of this size or
/// more gets its own mapping, and `free` returns the mapping to the OS.
pub const MMAP_THRESHOLD_BYTES: usize = 1024 * 1024;

/// Fix the glibc mmap threshold at [`MMAP_THRESHOLD_BYTES`]. Call it first in
/// `main`, before the tokio runtime or any other thread starts. It returns
/// `true` when the threshold is set. On a platform with no glibc it does
/// nothing and returns `false`.
///
/// The glibc threshold starts at 128 KiB and is dynamic. When the program
/// frees a mapped block, glibc raises the mmap threshold to the size of that
/// block (to a maximum of 32 MiB) and the trim threshold to twice that size.
/// Later blocks of that size come from the arena of each thread, and an arena
/// does not return them. So each tokio thread that read one large file whole
/// (`grep`, `read`) kept about 32 MB of free memory. An explicit
/// `M_MMAP_THRESHOLD` turns off the dynamic growth. That is the purpose of
/// this call.
///
/// Measured with 15 `grep` calls (3 rounds of 5 concurrent) over a tree with
/// two 31.4 MB text files: about 650 MB RSS with 3 MB in use. With the
/// threshold fixed: 18 MB RSS, and about 0.05 s more wall time for the 15
/// calls. A later `malloc_trim(0)` releases almost nothing.
pub fn fix_mmap_threshold() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `mallopt` takes two integers and no pointer. It sets fields
        // of the allocator state, which glibc locks.
        unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD_BYTES as libc::c_int) == 1 }
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}
