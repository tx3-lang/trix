//! `trix publish` credential wiring. The selection and host-binding rules
//! are unit tests in `src/commands/publish.rs`; these probe that `run`
//! applies them before building anything (no tx3c exists here, so a build
//! would fail with "tool tx3c not found").

use crate::harness::*;

/// A publishable project whose registry is `registry_url`.
fn project(registry_url: &str) -> TestContext {
    let ctx = TestContext::new();
    ctx.write_file(
        "trix.toml",
        &format!(
            "[protocol]\nname = \"widget\"\nscope = \"acme\"\nversion = \"0.1.0\"\nmain = \"main.tx3\"\nrepository = \"https://github.com/acme/widget\"\n\n[ledger]\nfamily = \"cardano\"\n\n[registry]\nurl = \"{registry_url}\"\n"
        ),
    );
    ctx.write_file("main.tx3", "");
    ctx
}

fn assert_before_build(result: &CommandResult) {
    assert!(
        !result.combined().contains("tx3c"),
        "the credential must be checked before the build:\n{}",
        result.combined()
    );
}

#[test]
fn incomplete_credential_fails_before_build() {
    let ctx = project("https://oci.tx3.land");
    let result = ctx.run_trix_with_env(&["publish"], &[("TX3_REGISTRY_USERNAME", "alice")]);
    assert_failure_mentioning(&result, "TX3_REGISTRY_PASSWORD");
    assert_before_build(&result);
}

#[test]
fn credential_is_not_sent_to_another_registry() {
    let ctx = project("http://evil.example");
    let result = ctx.run_trix_with_env(
        &["publish"],
        &[
            ("TX3_REGISTRY_USERNAME", "alice"),
            ("TX3_REGISTRY_PASSWORD", "s3cret"),
        ],
    );
    assert_failure_mentioning(
        &result,
        "refusing to send the registry credential to evil.example",
    );
    assert!(!result.combined().contains("s3cret"));
    assert_before_build(&result);
}

#[test]
fn credential_is_not_sent_over_plain_http_by_default() {
    let ctx = project("http://oci.tx3.land");
    let result = ctx.run_trix_with_env(
        &["publish"],
        &[
            ("TX3_REGISTRY_USERNAME", "alice"),
            ("TX3_REGISTRY_PASSWORD", "s3cret"),
        ],
    );
    assert_failure_mentioning(
        &result,
        "refusing to send the registry credential over plain http",
    );
    assert!(
        result
            .combined()
            .contains("TX3_REGISTRY_HOST=http://oci.tx3.land")
    );
    assert!(!result.combined().contains("s3cret"));
    assert_before_build(&result);
}

#[test]
fn host_variable_admits_a_local_registry() {
    let ctx = project("http://localhost:5000");
    let result = ctx.run_trix_with_env(
        &["publish"],
        &[
            ("TX3_REGISTRY_USERNAME", "alice"),
            ("TX3_REGISTRY_PASSWORD", "s3cret"),
            ("TX3_REGISTRY_HOST", "http://localhost:5000"),
        ],
    );
    // The credential check passes, so the run reaches the build, which fails here.
    assert_failure_mentioning(&result, "tx3c");
    assert!(
        !result.combined().contains("refusing"),
        "{}",
        result.combined()
    );
    assert!(!result.combined().contains("s3cret"));
}
