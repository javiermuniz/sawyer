//! Run the same loopback checks as the managed binary qualification.
#[cfg(target_os = "linux")]
#[test]
fn platform_host_routing_and_seeded_resume() {
    let status = std::process::Command::new("python3")
        .args(["-I", "-B"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/host_contract/check.py"
        ))
        .arg(env!("CARGO_BIN_EXE_sawyer"))
        .status()
        .expect("start the Linux PTY fixture");
    assert!(status.success(), "host contract: {status}");
}
