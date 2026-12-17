//! `arch-lint check --preset` and `--fail-on`: issue #53.
//!
//! One test group per acceptance item of the issue. Each test builds a
//! throwaway project and runs the binary cargo built for this test
//! (`CARGO_BIN_EXE_arch-lint`).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

const UNWRAP_SRC: &str = "pub fn f(v: Option<u8>) -> u8 { v.unwrap() }\n";

/// A public function without a doc comment: reported by `require-doc-comments`,
/// which only the `strict` preset runs.
const UNDOCUMENTED_SRC: &str = "pub fn f() {}\n";

/// An `.unwrap()` inside `#[cfg(test)]`, which only `strict` reports by default.
const TEST_UNWRAP_SRC: &str = "#[cfg(test)]\n\
                               mod tests {\n    \
                               fn t(v: Option<u8>) -> u8 {\n        \
                               v.unwrap()\n    \
                               }\n\
                               }\n";

/// `no-unwrap-expect` reports a warning, so nothing fails at the default
/// `fail_on`.
const WARNING_ONLY: &str = "preset = \"recommended\"\n\n\
                            [rules.no-unwrap-expect]\nseverity = \"warning\"\n";

const ONE_RULE: &str = "no-unwrap-expect";

const TS_LAYERS_CONFIG: &str = r#"
[[layers]]
name = "domain"
packages = ["com.example.domain"]

[[layers]]
name = "infra"
packages = ["com.example.infra"]

[dependencies]
domain = []
infra = ["domain"]
"#;

fn project(config: &str, src: &str) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir(dir.path().join("src")).expect("mkdir src");
    fs::write(dir.path().join("src/lib.rs"), src).expect("write lib.rs");
    fs::write(dir.path().join("arch-lint.toml"), config).expect("write config");
    dir
}

fn arch_lint(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arch-lint"))
        .args(args)
        .arg(root)
        // Keep the global config out of the picture.
        .env("ARCH_LINT_CONFIG_DIR", root.join("no-global-config"))
        .output()
        .expect("run arch-lint")
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("exit code")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

// ── Acceptance 1 ──

#[test]
fn preset_overrides_the_one_in_the_file() {
    let dir = project("preset = \"minimal\"\n", UNDOCUMENTED_SRC);

    let plain = arch_lint(dir.path(), &["check"]);
    assert_eq!(code(&plain), 0, "{}", stdout(&plain));
    assert!(!stdout(&plain).contains("AL012"), "{}", stdout(&plain));

    let strict = arch_lint(dir.path(), &["check", "--preset", "strict"]);
    assert!(stdout(&strict).contains("AL012"), "{}", stdout(&strict));
}

// ── Acceptance 2 ──

#[test]
fn fail_on_warning_fails_a_run_that_only_has_warnings() {
    let dir = project(WARNING_ONLY, UNWRAP_SRC);

    let plain = arch_lint(dir.path(), &["check"]);
    let strict = arch_lint(dir.path(), &["check", "--fail-on", "warning"]);

    assert_eq!(code(&plain), 0, "{}", stdout(&plain));
    assert_eq!(code(&strict), 1, "{}", stderr(&strict));
    assert!(stdout(&plain).contains("AL001"), "{}", stdout(&plain));
    assert_eq!(stdout(&plain), stdout(&strict));
}

// ── Acceptance 3 ──

#[test]
fn fail_on_error_overrides_fail_on_in_the_file() {
    let config = "fail_on = \"warning\"\n\n\
                  [rules.no-unwrap-expect]\nseverity = \"warning\"\n";
    let dir = project(config, UNWRAP_SRC);

    let plain = arch_lint(dir.path(), &["check"]);
    let relaxed = arch_lint(dir.path(), &["check", "--fail-on", "error"]);

    assert_eq!(code(&plain), 1, "{}", stderr(&plain));
    assert_eq!(code(&relaxed), 0, "{}", stderr(&relaxed));
}

// ── Acceptance 4 ──

#[test]
fn rule_tables_still_apply_under_preset() {
    let config = "preset = \"minimal\"\n\n\
                  [rules.require-doc-comments]\nenabled = false\n";
    let dir = project(config, UNDOCUMENTED_SRC);

    let out = arch_lint(dir.path(), &["check", "--preset", "strict"]);
    assert!(!stdout(&out).contains("AL012"), "{}", stdout(&out));
}

#[test]
fn rule_options_still_apply_under_preset() {
    let dir = project("preset = \"recommended\"\n", TEST_UNWRAP_SRC);
    let out = arch_lint(dir.path(), &["check", "--preset", "strict"]);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(stdout(&out).contains("AL001"), "{}", stdout(&out));

    let config = "preset = \"recommended\"\n\n\
                  [rules.no-unwrap-expect]\nallow_in_tests = true\n";
    let dir = project(config, TEST_UNWRAP_SRC);
    let out = arch_lint(dir.path(), &["check", "--preset", "strict"]);
    assert!(!stdout(&out).contains("AL001"), "{}", stdout(&out));
}

// ── Acceptance 5 ──

#[test]
fn unknown_preset_exits_2_and_names_the_valid_ones() {
    let dir = project("preset = \"recommended\"\n", UNWRAP_SRC);
    let out = arch_lint(dir.path(), &["check", "--preset", "nope"]);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("recommended, strict, minimal"), "{err}");
}

#[test]
fn unknown_fail_on_exits_2_and_names_the_valid_ones() {
    let dir = project("preset = \"recommended\"\n", UNWRAP_SRC);
    let out = arch_lint(dir.path(), &["check", "--fail-on", "nope"]);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("error, warning, info"), "{err}");
}

// ── Acceptance 6 ──

#[test]
fn preset_with_rules_exits_2() {
    let dir = project("preset = \"recommended\"\n", UNWRAP_SRC);
    let args = ["check", "--preset", "strict", "--rules", ONE_RULE];
    let out = arch_lint(dir.path(), &args);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    let err = stderr(&out);
    assert!(err.contains("--preset"), "{err}");
    assert!(err.contains("--rules"), "{err}");
}

#[test]
fn fail_on_with_rules_works() {
    let dir = project(WARNING_ONLY, UNWRAP_SRC);
    let args = ["check", "--fail-on", "warning", "--rules", ONE_RULE];
    let out = arch_lint(dir.path(), &args);
    assert_eq!(code(&out), 1, "{}", stderr(&out));
    assert!(stdout(&out).contains("AL001"), "{}", stdout(&out));
}

// ── Acceptance 7 ──

#[test]
fn tree_sitter_engine_refuses_preset() {
    let dir = project(TS_LAYERS_CONFIG, "pub fn f() {}\n");
    let out = arch_lint(dir.path(), &["check", "--preset", "strict"]);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("--preset is only supported by the syn engine"),
        "{err}"
    );
}

#[test]
fn tree_sitter_engine_refuses_fail_on() {
    let dir = project(TS_LAYERS_CONFIG, "pub fn f() {}\n");
    let out = arch_lint(dir.path(), &["check", "--fail-on", "warning"]);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
    let err = stderr(&out);
    assert!(
        err.contains("--fail-on is only supported by the syn engine"),
        "{err}"
    );
}

// ── Acceptance 8 ──

#[test]
fn fail_on_with_baseline_looks_only_at_new_violations() {
    let dir = project(WARNING_ONLY, UNWRAP_SRC);
    let baseline = dir.path().join("b.toml");
    let baseline = baseline.to_str().expect("utf-8 path");
    let write = ["check", "--baseline", baseline, "--update-baseline"];
    let update = arch_lint(dir.path(), &write);
    assert_eq!(code(&update), 0, "{}", stderr(&update));

    let args = ["check", "--baseline", baseline, "--fail-on", "warning"];
    let known = arch_lint(dir.path(), &args);
    assert_eq!(code(&known), 0, "{}", stderr(&known));
    let err = stderr(&known);
    assert!(err.contains("baseline: 1 suppressed"), "{err}");

    fs::write(dir.path().join("src/other.rs"), UNWRAP_SRC).expect("write other.rs");
    let fresh = arch_lint(dir.path(), &args);
    assert_eq!(code(&fresh), 1, "{}", stderr(&fresh));
}
