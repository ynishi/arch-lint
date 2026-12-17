//! CLI-level coverage of `[[deny-return]]` (ALD012), `[[deny-type]]` (ALD013)
//! and `[[deny-call]]` (ALD014): the exit code and the place of each report,
//! `list-rules` (table and `--json`), and a configuration error. The three
//! rules run together over one project, each configured as in its issue
//! (#51, #47, #52).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const SCOPES: &str = r#"
[[scopes]]
name = "domain"
paths = ["src/domain/**"]
"#;

const DENY_RULES: &str = r#"
[[deny-return]]
name = "typed-errors-in-domain"
scope = "domain"
visibility = "pub"
pattern = "^Result<.*, (String|Box<dyn .*>)>$"
message = "Return a typed error from the domain."
severity = "error"

[[deny-type]]
name = "typed-domain-values"
scope = "domain"
on = ["field", "param"]
names = "^(id|kind|mode|status|state)$|_(id|kind|mode|status|state)$"
types = "^(Option<)?&?(String|str)>?$"
message = "parse it once at the boundary: an enum for a closed set, a newtype for an id."

[[deny-call]]
name = "domain-is-silent"
scope = "domain"
macros = ["println", "eprintln", "dbg"]
methods = ["block_on"]
message = "The domain does not print or block."
severity = "error"
"#;

/// #51: two violations, at `find` and `load`, and none at `count`.
const USER_RS: &str = r#"pub fn find(name: &str) -> Result<User, String> { todo!() }
pub fn load() -> Result<User, Box<dyn std::error::Error>> { todo!() }
pub fn count() -> usize { 0 }
"#;

/// #47: three violations, at `id`, `status` and `job_id`, and none at `note`.
const JOB_RS: &str = r#"pub struct Job {
    pub id: String,
    pub status: String,
    pub note: String,
}

pub fn find(job_id: &str) {}
"#;

/// #52: a macro as a statement, with a path and inside an expression, and a
/// method call.
const SERVICE_RS: &str = r#"pub fn run(handle: Handle) {
    println!("x");
    std::println!("x");
    dbg!(1);
    let seen = dbg!(2);
    handle.block_on(fut);
}
"#;

/// The same things outside the scope: nothing is reported.
const INFRA_RS: &str = r#"pub fn emit(handle: Handle, job_id: String) -> Result<User, String> {
    println!("x");
    handle.block_on(fut);
    todo!()
}

pub struct Row {
    pub id: String,
}
"#;

fn project(config: &str, files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    for (relative, content) in files {
        let path = dir.path().join(relative);
        fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
        fs::write(path, content).expect("write file");
    }
    fs::write(dir.path().join("arch-lint.toml"), config).expect("write config");
    dir
}

fn arch_lint(root: Option<&Path>, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_arch-lint"));
    command.args(args);
    if let Some(root) = root {
        command
            .arg(root)
            // Keep the global config out of the picture.
            .env("ARCH_LINT_CONFIG_DIR", root.join("no-global-config"));
    }
    command.output().expect("run arch-lint")
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("exit code")
}

/// One violation of the JSON report as `<code> <rule> <file>:<line>:<column>`.
fn describe(violation: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let location = &violation["location"];
    let file = text(&location["file"]).replace('\\', "/");
    format!(
        "{} {} {file}:{}:{}",
        text(&violation["code"]),
        text(&violation["rule"]),
        location["line"],
        location["column"],
    )
}

/// The declarative (`ALD`) violations of a `--format json` report, sorted.
fn declarative_reports(out: &Output) -> Vec<String> {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("not JSON: {e}: {stdout}"));
    let mut reports: Vec<String> = value["violations"]
        .as_array()
        .expect("violations array")
        .iter()
        .filter(|v| v["code"].as_str().is_some_and(|c| c.starts_with("ALD")))
        .map(describe)
        .collect();
    reports.sort();
    reports
}

/// The three rules, run together, report each violation at its code and its
/// place, and nothing outside the scope.
#[test]
fn the_three_rules_report_their_code_and_place() {
    let config = format!("{SCOPES}{DENY_RULES}");
    let dir = project(
        &config,
        &[
            ("src/domain/user.rs", USER_RS),
            ("src/domain/job.rs", JOB_RS),
            ("src/domain/service.rs", SERVICE_RS),
            ("src/infra/log.rs", INFRA_RS),
        ],
    );

    let out = arch_lint(Some(dir.path()), &["check", "--format", "json"]);

    assert_eq!(code(&out), 1, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(
        declarative_reports(&out),
        [
            "ALD012 typed-errors-in-domain src/domain/user.rs:1:8",
            "ALD012 typed-errors-in-domain src/domain/user.rs:2:8",
            "ALD013 typed-domain-values src/domain/job.rs:2:9",
            "ALD013 typed-domain-values src/domain/job.rs:3:9",
            "ALD013 typed-domain-values src/domain/job.rs:7:13",
            "ALD014 domain-is-silent src/domain/service.rs:2:5",
            "ALD014 domain-is-silent src/domain/service.rs:3:10",
            "ALD014 domain-is-silent src/domain/service.rs:4:5",
            "ALD014 domain-is-silent src/domain/service.rs:5:16",
            "ALD014 domain-is-silent src/domain/service.rs:6:12",
        ]
    );
}

/// `arch-lint list-rules` names the three rules in the table.
#[test]
fn list_rules_shows_the_three_rules() {
    let out = arch_lint(None, &["list-rules"]);
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);

    for (ald_code, name) in [
        ("ALD012", "deny-return"),
        ("ALD013", "deny-type"),
        ("ALD014", "deny-call"),
    ] {
        assert!(stdout.contains(ald_code), "{ald_code}: {stdout}");
        assert!(stdout.contains(name), "{name}: {stdout}");
    }
}

/// `arch-lint list-rules --json` describes each rule's table and its keys.
#[test]
fn list_rules_json_describes_the_three_rules() {
    let out = arch_lint(None, &["list-rules", "--json"]);
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let value: Value = serde_json::from_str(&stdout).expect("valid JSON");
    let entries = value.as_array().expect("a JSON array");

    for (ald_code, name, keys) in [
        ("ALD012", "deny-return", &["pattern"][..]),
        ("ALD013", "deny-type", &["names", "types"][..]),
        ("ALD014", "deny-call", &["macros", "methods"][..]),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.get("code") == Some(&Value::String(ald_code.into())))
            .unwrap_or_else(|| panic!("no {ald_code} entry: {stdout}"));

        assert_eq!(entry["name"], Value::String(name.into()), "{stdout}");
        assert_eq!(entry["table"], Value::String(name.into()), "{stdout}");
        assert!(entry["options"].get("$ref").is_none(), "{stdout}");
        for key in keys {
            assert!(
                entry["options"]["properties"][key].is_object(),
                "{ald_code} {key}: {stdout}"
            );
        }
    }

    // The limit on method names is part of what the key says.
    let deny_call = entries
        .iter()
        .find(|entry| entry.get("code") == Some(&Value::String("ALD014".into())))
        .expect("ALD014 entry");
    let methods = deny_call["options"]["properties"]["methods"]["description"]
        .as_str()
        .expect("the description of `methods`");
    assert!(methods.contains("receiver"), "{methods}");
}

/// A configuration error is exit code 2, and names where it is.
#[test]
fn a_configuration_error_exits_2() {
    let cases = [
        (
            "[[deny-return]]\nname = \"bad\"\nscope = \"domain\"\npattern = \"^(?!Result<.*, String>$).*$\"\nmessage = \"m\"\n",
            "deny-return 'bad'.pattern",
            "look-around",
        ),
        (
            "[[deny-type]]\nname = \"bad\"\nscope = \"domain\"\nnames = \"(unclosed\"\ntypes = \"^String$\"\nmessage = \"m\"\n",
            "deny-type 'bad'.names",
            "invalid regex",
        ),
        (
            "[[deny-type]]\nname = \"bad\"\nscope = \"domain\"\nnames = \"^id$\"\ntypes = \"unclosed(\"\nmessage = \"m\"\n",
            "deny-type 'bad'.types",
            "invalid regex",
        ),
        (
            "[[deny-call]]\nname = \"bad\"\nscope = \"domain\"\nmessage = \"m\"\n",
            "deny-call 'bad'",
            "at least one name",
        ),
        (
            "[[deny-call]]\nname = \"bad\"\nscope = \"domain\"\nmacros = [\"println!\"]\nmessage = \"m\"\n",
            "deny-call 'bad'.macros[0]",
            "invalid call name",
        ),
    ];

    for (rule, place, reason) in cases {
        let dir = project(
            &format!("{SCOPES}{rule}"),
            &[("src/domain/a.rs", "pub fn f() {}\n")],
        );

        let out = arch_lint(Some(dir.path()), &["check"]);

        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(code(&out), 2, "{place}: {stderr}");
        assert!(stderr.contains(place), "{place}: {stderr}");
        assert!(stderr.contains(reason), "{reason}: {stderr}");
    }
}
