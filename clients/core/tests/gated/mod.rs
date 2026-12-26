//! How a test that needs something from the machine (a Python with the brain,
//! a desktop it may use) skips, shared by the tests of this crate and of
//! `clients/windows`. CI sets `SKYNET_REQUIRE_E2E=1`, so there no such test
//! can pass without running.

const REQUIRE: &str = "SKYNET_REQUIRE_E2E";

/// Says why the calling test skips; the test then returns. With
/// `SKYNET_REQUIRE_E2E=1` the test fails here instead.
pub fn skip(why: &str) {
    assert!(std::env::var(REQUIRE).as_deref() != Ok("1"), "{REQUIRE}=1: this test may not skip: {why}");
    eprintln!("skipped: {why}");
}
