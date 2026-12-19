//! The effect of [`sawyer_tools::malloc::fix_mmap_threshold`] on glibc.
//!
//! This file holds one test for each platform, so the test has a process of
//! its own. The setup changes the allocator of the whole process, and the
//! counters it reads cover the whole process.

/// With the dynamic threshold of glibc, the free of a 16 MiB block raises the
/// mmap threshold to 16 MiB. The next 8 MiB block then comes from an arena,
/// and the arena keeps it after the free. With the fixed threshold, the block
/// is a mapping of its own, and the free returns it to the OS.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn platform_fixed_threshold_keeps_a_large_block_out_of_the_arena() {
    use std::hint::black_box;

    const MIB: usize = 1024 * 1024;

    /// Bytes in blocks that glibc got from `mmap`.
    fn mapped_bytes() -> usize {
        // SAFETY: `mallinfo2` takes no argument and returns a plain struct.
        unsafe { libc::mallinfo2() }.hblkhd
    }

    assert!(sawyer_tools::malloc::fix_mmap_threshold());

    drop(black_box(vec![1u8; 16 * MIB]));
    let before = mapped_bytes();
    let block = black_box(vec![1u8; 8 * MIB]);
    let held = mapped_bytes();
    drop(block);
    let after = mapped_bytes();

    assert!(
        held >= before + 8 * MIB,
        "the 8 MiB block is not a mapping: {before} then {held}"
    );
    assert_eq!(after, before, "the free did not release the mapping");
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[test]
fn platform_no_glibc_gets_no_change() {
    assert!(!sawyer_tools::malloc::fix_mmap_threshold());
}
