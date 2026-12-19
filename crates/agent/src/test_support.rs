//! One definition of the reusable real-composition fixtures per test binary.
#[allow(dead_code)]
#[path = "../tests/support/composition_fixture.rs"]
pub(crate) mod fixture;
#[path = "../tests/support/composition_host.rs"]
pub(crate) mod host;
