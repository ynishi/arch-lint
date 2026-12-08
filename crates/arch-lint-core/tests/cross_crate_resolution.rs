//! Integration test: a path that starts with the name a package gives another
//! package of the project (`use app_infra::db::Pool;`) is followed by the scope
//! rules (`ALD003`, `ALD004`) and the scope graph (`ALD009`-`ALD011`), by the
//! names the `Cargo.toml` of the referencing package gives it.
//!
//! Each fixture is built under a tempdir; none is committed.

use arch_lint_core::declarative::{self, model::DeclarativeConfig, model::ScopeName};
use arch_lint_core::{
    Analyzer, EdgeKind, ProjectContext, ProjectRule, ProjectRuleBox, ScopeGraph, Violation,
};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const VIRTUAL_ROOT: &str = "[workspace]\nmembers = [\"crates/*\"]\n";

const INFRA_DEPENDENCY: &str = "\n[dependencies]\napp-infra = { path = \"../app-infra\" }\n";

const DOMAIN_FILE: &str = "crates/app-domain/src/service.rs";

/// A manifest of version 0.1.0; `edition` is written when given.
fn manifest(name: &str, edition: Option<&str>, body: &str) -> String {
    let edition = edition.map_or_else(String::new, |edition| format!("edition = \"{edition}\"\n"));
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{edition}{body}")
}

/// The manifest of `app-domain`, edition 2021, with `body` after its package.
fn domain_manifest(body: &str) -> String {
    manifest("app-domain", Some("2021"), body)
}

fn infra_manifest() -> String {
    manifest("app-infra", Some("2021"), "")
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("has parent")).expect("mkdir");
    std::fs::write(path, content).expect("write file");
}

/// A project of the files given, each written under its relative path.
fn project(files: &[(&str, &str)]) -> TempDir {
    let tmp = TempDir::new().expect("tempdir");
    for (relative, content) in files {
        write(tmp.path(), relative, content);
    }
    tmp
}

/// The workspace of the issue: a virtual root, `app-domain` (which depends on
/// `app-infra` by name, unless `domain_manifest` says otherwise) and
/// `app-infra`, with `files` of the project besides.
fn workspace(domain_manifest: &str, files: &[(&str, &str)]) -> TempDir {
    let infra = infra_manifest();
    let mut all = vec![
        ("Cargo.toml", VIRTUAL_ROOT),
        ("crates/app-domain/Cargo.toml", domain_manifest),
        ("crates/app-infra/Cargo.toml", infra.as_str()),
        ("crates/app-infra/src/db.rs", "pub fn connect() {}\n"),
    ];
    all.extend_from_slice(files);
    project(&all)
}

const SCOPES: &str = "[[scopes]]\nname = \"domain\"\npaths = [\"crates/app-domain/src/**\"]\n\n\
                      [[scopes]]\nname = \"infra\"\npaths = [\"crates/app-infra/src/**\"]\n\n";

/// The config of the issue: `domain` must not depend on `infra`; `extra` is
/// added to the `[[deny-scope-dep]]` block.
fn deny_config(extra: &str) -> String {
    format!(
        "{SCOPES}[[deny-scope-dep]]\nfrom = \"domain\"\nto = [\"infra\"]\n\
         message = \"Domain must not use infra.\"\nseverity = \"error\"\n{extra}\n"
    )
}

fn name(s: &str) -> ScopeName {
    ScopeName::new(s).expect("valid scope name")
}

struct CaptureGraphRule {
    captured: Arc<Mutex<Option<ScopeGraph>>>,
}

impl ProjectRule for CaptureGraphRule {
    fn name(&self) -> &'static str {
        "capture-scope-graph"
    }

    fn code(&self) -> &'static str {
        "TEST-CAPTURE"
    }

    fn check_project(&self, ctx: &ProjectContext) -> Vec<Violation> {
        *self.captured.lock().expect("lock") = Some(ctx.scope_graph().clone());
        vec![]
    }
}

/// Runs the analyzer on `root` with every declarative rule of `toml` and returns
/// the violations and the scope graph.
///
/// Asserts on the way that the graph `analyze()` hands to project rules equals
/// `Analyzer::scope_graph()`, so every fixture checks that the two agree.
fn run(root: &Path, toml: &str) -> (Vec<Violation>, ScopeGraph) {
    let config: Arc<DeclarativeConfig> =
        Arc::new(declarative::load_config_from_toml(toml).expect("config should load"));
    let captured: Arc<Mutex<Option<ScopeGraph>>> = Arc::new(Mutex::new(None));
    let capture: ProjectRuleBox = Box::new(CaptureGraphRule {
        captured: Arc::clone(&captured),
    });

    let mut builder = Analyzer::builder()
        .root(root)
        .declarative(Arc::clone(&config))
        .project_rule_box(capture);
    for rule in declarative::create_rules_shared(&config) {
        builder = builder.rule_box(rule);
    }
    for rule in declarative::create_project_rules_shared(&config) {
        builder = builder.project_rule_box(rule);
    }
    let analyzer = builder.build().expect("analyzer should build");
    let result = analyzer.analyze().expect("analysis should succeed");

    let analyzed = captured
        .lock()
        .expect("lock")
        .clone()
        .expect("project rule should have run");
    assert_eq!(
        analyzed,
        analyzer.scope_graph().expect("scope graph should build"),
        "analyze() and scope_graph() must agree"
    );
    (result.violations, analyzed)
}

/// The violations of `code`.
fn of_code<'a>(violations: &'a [Violation], code: &str) -> Vec<&'a Violation> {
    violations.iter().filter(|v| v.code == code).collect()
}

/// The `ALD003` violations, with the file and the line each is at.
fn scope_dep_hits(violations: &[Violation]) -> Vec<(String, usize)> {
    of_code(violations, "ALD003")
        .iter()
        .map(|v| (v.location.file.display().to_string(), v.location.line))
        .collect()
}

/// `domain` is everything of `app-domain`, build script and tests included, and
/// must not depend on the `src/` of `app-infra`.
const WHOLE_DOMAIN_CONFIG: &str =
    "[[scopes]]\nname = \"domain\"\npaths = [\"crates/app-domain/**\"]\n\n\
     [[scopes]]\nname = \"infra\"\npaths = [\"crates/app-infra/src/**\"]\n\n\
     [[deny-scope-dep]]\nfrom = \"domain\"\nto = [\"infra\"]\n\
     message = \"Domain must not use infra.\"\n";

/// The module with a glob of an external crate, which hides nothing.
const EXTERNAL_GLOB: &str = "use std::io::prelude::*;\n";

/// The `use` line of a module whose first line is a glob of an external
/// crate.
#[test]
fn use_of_a_member_crate_is_reported_by_ald003() {
    let code = format!("{EXTERNAL_GLOB}use app_infra::db::Pool;\n");
    let tmp = workspace(&domain_manifest(INFRA_DEPENDENCY), &[(DOMAIN_FILE, &code)]);

    let (violations, graph) = run(tmp.path(), &deny_config(""));

    assert_eq!(scope_dep_hits(&violations), [(DOMAIN_FILE.to_string(), 2)]);
    let violation = of_code(&violations, "ALD003")[0];
    assert!(
        violation.message.contains("`app_infra::db::Pool`"),
        "{}",
        violation.message
    );
    assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 1);
}

/// A path in code, with a macro in the function, and with
/// `check-inline = false`.
#[test]
fn inline_path_to_a_member_crate_is_reported_unless_check_inline_is_off() {
    let code = format!(
        "{EXTERNAL_GLOB}pub fn f() {{\n    println!(\"x\");\n    app_infra::db::connect();\n}}\n"
    );
    let tmp = workspace(&domain_manifest(INFRA_DEPENDENCY), &[(DOMAIN_FILE, &code)]);

    let (violations, _) = run(tmp.path(), &deny_config(""));
    assert_eq!(scope_dep_hits(&violations), [(DOMAIN_FILE.to_string(), 4)]);

    let (violations, graph) = run(tmp.path(), &deny_config("check-inline = false\n"));
    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
    // The graph records every reference, whatever `check-inline` says.
    let sites = graph.sites(&name("domain"), &name("infra"));
    assert_eq!(sites.len(), 1, "{sites:#?}");
    assert_eq!(sites[0].kind, EdgeKind::Inline);
}

/// Every rule that reads the references between scopes: the
/// per-file `ALD003` and `ALD004`, the graph rules `ALD009`-`ALD011`.
#[test]
fn every_scope_rule_follows_a_member_crate() {
    let infra_manifest = manifest(
        "app-infra",
        Some("2021"),
        "\n[dependencies]\napp-domain = { path = \"../app-domain\" }\n",
    );
    let toml = format!(
        "{SCOPES}[[scopes]]\nname = \"shared\"\npaths = [\"crates/shared/src/**\"]\n\n\
         [[deny-scope-dep]]\nfrom = \"domain\"\nto = [\"infra\"]\n\
         message = \"Domain must not use infra.\"\n\n\
         [[layering]]\nname = \"layers\"\norder = [\"infra\", \"domain\"]\n\
         message = \"Layers may only depend downward.\"\n\n\
         [[acyclic]]\n\n\
         [[independent]]\nscopes = [\"domain\", \"infra\"]\n\n\
         [[allow-dep]]\nfrom = \"domain\"\nto = [\"shared\"]\n"
    );
    let domain_code = "use app_infra::db::Pool;\npub fn f() { app_infra::db::connect(); }\n";
    let tmp = workspace(
        &domain_manifest(INFRA_DEPENDENCY),
        &[
            (DOMAIN_FILE, domain_code),
            ("crates/app-infra/Cargo.toml", &infra_manifest),
            (
                "crates/app-infra/src/cache.rs",
                "use app_domain::model::User;\n",
            ),
        ],
    );

    let (violations, graph) = run(tmp.path(), &toml);

    assert_eq!(of_code(&violations, "ALD003").len(), 2, "{violations:#?}");
    assert_eq!(of_code(&violations, "ALD004").len(), 2, "{violations:#?}");
    for code in ["ALD009", "ALD010", "ALD011"] {
        assert!(
            !of_code(&violations, code).is_empty(),
            "{code} in {violations:#?}"
        );
    }

    let sites = graph.sites(&name("domain"), &name("infra"));
    let kinds: Vec<EdgeKind> = sites.iter().map(|site| site.kind).collect();
    assert_eq!(kinds, [EdgeKind::Use, EdgeKind::Inline], "{sites:#?}");
    assert!(graph.has_edge(&name("infra"), &name("domain")));
}

/// A renamed dependency is called by its key, and the package name
/// is not a name of it.
#[test]
fn renamed_dependency_is_followed_by_its_key() {
    let domain = domain_manifest(
        "\n[dependencies]\ndb = { package = \"app-infra\", path = \"../app-infra\" }\n",
    );
    let tmp = workspace(
        &domain,
        &[
            ("crates/app-domain/src/renamed.rs", "use db::db::Pool;\n"),
            (
                "crates/app-domain/src/original.rs",
                "use app_infra::db::Pool;\n",
            ),
        ],
    );

    let (violations, _) = run(tmp.path(), &deny_config(""));

    assert_eq!(
        scope_dep_hits(&violations),
        [("crates/app-domain/src/renamed.rs".to_string(), 1)]
    );
}

/// A library with its own name is called by it, and the package name
/// is not a name of it.
#[test]
fn lib_name_is_the_name_in_code() {
    let infra = manifest("app-infra", Some("2021"), "\n[lib]\nname = \"infra_lib\"\n");
    let tmp = workspace(
        &domain_manifest(INFRA_DEPENDENCY),
        &[
            ("crates/app-infra/Cargo.toml", &infra),
            (
                "crates/app-domain/src/by_lib.rs",
                "use infra_lib::db::Pool;\n",
            ),
            (
                "crates/app-domain/src/by_package.rs",
                "use app_infra::db::Pool;\n",
            ),
        ],
    );

    let (violations, _) = run(tmp.path(), &deny_config(""));

    assert_eq!(
        scope_dep_hits(&violations),
        [("crates/app-domain/src/by_lib.rs".to_string(), 1)]
    );
}

/// A name that is not a dependency of the package reaches nothing, a
/// version dependency included.
#[test]
fn a_name_that_is_not_a_dependency_reaches_nothing() {
    let domain = domain_manifest("\n[dependencies]\nserde = \"1\"\n");
    let code = "use serde::Serialize;\nuse app_infra::db::Pool;\nuse other_crate::x::Y;\n";
    let tmp = workspace(&domain, &[(DOMAIN_FILE, code)]);

    let (violations, graph) = run(tmp.path(), &deny_config(""));

    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
    assert_eq!(graph.edge_count(), 0, "{graph:#?}");
}

/// `workspace = true` takes the path from `[workspace.dependencies]`, which
/// is relative to the workspace root.
#[test]
fn a_workspace_dependency_is_followed() {
    let root = format!(
        "{VIRTUAL_ROOT}\n[workspace.dependencies]\napp-infra = {{ path = \"crates/app-infra\" }}\n"
    );
    let domain = domain_manifest("\n[dependencies]\napp-infra = { workspace = true }\n");
    let infra = infra_manifest();
    let tmp = project(&[
        ("Cargo.toml", &root),
        ("crates/app-domain/Cargo.toml", &domain),
        ("crates/app-infra/Cargo.toml", &infra),
        (DOMAIN_FILE, "use app_infra::db::Pool;\n"),
    ]);

    let (violations, _) = run(tmp.path(), &deny_config(""));

    assert_eq!(scope_dep_hits(&violations), [(DOMAIN_FILE.to_string(), 1)]);
}

/// A package that does not write an edition is of edition 2015, whose use
/// paths do not start with a crate name.
#[test]
fn package_without_an_edition_follows_nothing() {
    let domain = manifest("app-domain", None, INFRA_DEPENDENCY);
    let tmp = workspace(&domain, &[(DOMAIN_FILE, "use app_infra::db::Pool;\n")]);

    let (violations, graph) = run(tmp.path(), &deny_config(""));

    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
    assert_eq!(graph.edge_count(), 0, "{graph:#?}");
}

/// A build dependency is seen by the build script only, and a package
/// without a build script has none.
#[test]
fn build_dependency_is_seen_by_the_build_script_only() {
    let toml = WHOLE_DOMAIN_CONFIG;
    let build_dependency = "\n[build-dependencies]\napp-infra = { path = \"../app-infra\" }\n";
    let code = "use app_infra::db::Pool;\n";
    let files = [(DOMAIN_FILE, code), ("crates/app-domain/build.rs", code)];

    let tmp = workspace(&domain_manifest(build_dependency), &files);
    let (violations, _) = run(tmp.path(), toml);
    assert_eq!(
        scope_dep_hits(&violations),
        [("crates/app-domain/build.rs".to_string(), 1)]
    );

    let without_script = format!("build = false\n{build_dependency}");
    let tmp = workspace(&domain_manifest(&without_script), &files);
    let (violations, _) = run(tmp.path(), toml);
    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
}

/// With the analyzer root narrowed to a member, the member it depends on is
/// outside the root: it is not followed.
#[test]
fn a_dependency_outside_the_analyzer_root_is_not_followed() {
    let tmp = workspace(
        &domain_manifest(INFRA_DEPENDENCY),
        &[(DOMAIN_FILE, "use app_infra::db::Pool;\n")],
    );
    let (violations, _) = run(tmp.path(), &deny_config(""));
    assert_eq!(scope_dep_hits(&violations).len(), 1, "{violations:#?}");

    let narrowed = "[[scopes]]\nname = \"domain\"\npaths = [\"src/**\"]\n\n\
                    [[scopes]]\nname = \"infra\"\npaths = [\"src/infra/**\"]\n\n\
                    [[deny-scope-dep]]\nfrom = \"domain\"\nto = [\"infra\"]\n\
                    message = \"Domain must not use infra.\"\n";
    let (violations, graph) = run(&tmp.path().join("crates/app-domain"), narrowed);
    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
    assert_eq!(graph.edge_count(), 0, "{graph:#?}");
}

/// A package inside a package depends on its own, and a file belongs to
/// the nearest.
#[test]
fn nested_package_follows_its_own_dependencies() {
    let outer = domain_manifest("");
    let inner = manifest(
        "inner",
        Some("2021"),
        "\n[dependencies]\napp-infra = { path = \"../../app-infra\" }\n",
    );
    let toml = WHOLE_DOMAIN_CONFIG;
    let code = "use app_infra::db::Pool;\n";
    let tmp = workspace(
        &outer,
        &[
            ("crates/app-domain/inner/Cargo.toml", &inner),
            ("crates/app-domain/inner/src/lib.rs", code),
            ("crates/app-domain/src/lib.rs", code),
        ],
    );

    let (violations, _) = run(tmp.path(), toml);

    assert_eq!(
        scope_dep_hits(&violations),
        [("crates/app-domain/inner/src/lib.rs".to_string(), 1)]
    );
}

/// `[lib] path` is where the modules of a library are looked up: by the
/// `crate::` paths of the package itself, and by the paths of a package that
/// depends on it. The graph records both references.
#[test]
fn lib_path_is_the_source_root() {
    let lib_path = "\n[lib]\npath = \"lib/lib.rs\"\n";
    let domain = domain_manifest(&format!("{lib_path}{INFRA_DEPENDENCY}"));
    let infra = manifest("app-infra", Some("2021"), lib_path);
    let toml = "[[scopes]]\nname = \"domain\"\n\
                paths = [\"crates/app-domain/lib/domain/**\", \"crates/app-domain/lib/service.rs\"]\n\n\
                [[scopes]]\nname = \"infra\"\n\
                paths = [\"crates/app-domain/lib/infra/**\", \"crates/app-infra/lib/**\"]\n\n\
                [[deny-scope-dep]]\nfrom = \"domain\"\nto = [\"infra\"]\n\
                message = \"Domain must not use infra.\"\n";
    let tmp = workspace(
        &domain,
        &[
            ("crates/app-infra/Cargo.toml", &infra),
            ("crates/app-infra/lib/lib.rs", "pub mod db;\n"),
            ("crates/app-infra/lib/db.rs", "pub struct Pool;\n"),
            (
                "crates/app-domain/lib/lib.rs",
                "pub mod domain;\npub mod infra;\npub mod service;\n",
            ),
            (
                "crates/app-domain/lib/domain/mod.rs",
                "use crate::infra::db;\n",
            ),
            ("crates/app-domain/lib/infra/db.rs", "pub fn connect() {}\n"),
            (
                "crates/app-domain/lib/service.rs",
                "use app_infra::db::Pool;\n",
            ),
        ],
    );

    let (violations, graph) = run(tmp.path(), toml);

    let mut hits = scope_dep_hits(&violations);
    hits.sort();
    assert_eq!(
        hits,
        [
            ("crates/app-domain/lib/domain/mod.rs".to_string(), 1),
            ("crates/app-domain/lib/service.rs".to_string(), 1),
        ]
    );
    assert!(graph.has_edge(&name("domain"), &name("infra")));
    assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 2);
}

/// A manifest that cannot be parsed is skipped: its files fall back to the
/// enclosing package (here none), and the analysis goes on.
#[test]
fn manifest_that_does_not_parse_is_skipped() {
    let tmp = workspace(
        "[package\nname =",
        &[(DOMAIN_FILE, "use app_infra::db::Pool;\n")],
    );

    let (violations, graph) = run(tmp.path(), &deny_config(""));

    assert!(scope_dep_hits(&violations).is_empty(), "{violations:#?}");
    assert_eq!(graph.edge_count(), 0, "{graph:#?}");
}
