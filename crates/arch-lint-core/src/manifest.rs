//! `Cargo.toml` read as facts.
//!
//! This is the one place in the core that parses a manifest as TOML. What it
//! returns is plain data: the names, the edition, the build script and the
//! dependencies a manifest *writes*. What those facts mean (which package a
//! `path` dependency is, what a crate is called in code) is decided by
//! `Packages::link`, which is pure and never touches the file system.

use std::fmt;
use std::path::PathBuf;

use toml::Value;

/// What one `Cargo.toml` says that the analyzer needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManifestFacts {
    /// The `[package]` table; `None` for a virtual (`[workspace]` only)
    /// manifest.
    pub(crate) package: Option<PackageFacts>,
    /// The `[workspace]` table.
    pub(crate) workspace: Option<WorkspaceFacts>,
    /// What the manifest writes in a form the facts cannot take.
    pub(crate) issues: Vec<ManifestIssue>,
}

/// The `[package]` table, with the `[lib]` name and path and every dependency
/// table of the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackageFacts {
    /// `package.name`.
    pub(crate) name: Option<String>,
    /// `[lib] name`.
    pub(crate) lib_name: Option<String>,
    /// `[lib] path`.
    pub(crate) lib_path: LibPathFacts,
    /// `package.edition`.
    pub(crate) edition: EditionFacts,
    /// `package.workspace`: the directory of the workspace root, as written.
    pub(crate) workspace: Option<PathBuf>,
    /// `package.build`.
    pub(crate) build: BuildFacts,
    /// Every entry of `[dependencies]`, `[dev-dependencies]` and
    /// `[build-dependencies]`, `[target.*]` forms included.
    pub(crate) deps: Vec<DepFacts>,
}

/// How `package.edition` is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EditionFacts {
    /// Not written (Cargo then takes 2015).
    Absent,
    /// A string, as written (`"2021"`).
    Written(String),
    /// `edition.workspace = true`.
    Inherited,
    /// Written, but neither a string nor `workspace = true`.
    Malformed,
}

/// How `package.build` is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuildFacts {
    /// Not written, or `true`: the default `build.rs`.
    Default,
    /// `build = false`: no build script.
    Disabled,
    /// A path to the build script.
    Path(PathBuf),
    /// Written, but not a boolean or a string.
    Malformed,
}

/// How `[lib] path` is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LibPathFacts {
    /// Not written: the default `src/lib.rs`.
    Default,
    /// The crate root file of the library, relative to the package, as
    /// written.
    Path(PathBuf),
    /// Written, but not a string.
    Malformed,
}

/// The `[workspace]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceFacts {
    /// `[workspace.dependencies]`.
    pub(crate) deps: Vec<DepFacts>,
    /// `[workspace.package] edition`.
    pub(crate) edition: Option<String>,
}

/// Which dependency table an entry is in. `[target.*]` forms are folded into
/// the table they name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DepTable {
    /// `[dependencies]`.
    Normal,
    /// `[dev-dependencies]`.
    Dev,
    /// `[build-dependencies]`.
    Build,
}

/// Each dependency table with the key it has in a manifest.
const DEP_SECTIONS: [(DepTable, &str); 3] = [
    (DepTable::Normal, "dependencies"),
    (DepTable::Dev, "dev-dependencies"),
    (DepTable::Build, "build-dependencies"),
];

/// One dependency entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DepFacts {
    /// The table the entry is in.
    pub(crate) table: DepTable,
    /// The key of the entry.
    pub(crate) key: String,
    /// Where the entry says the package is.
    pub(crate) source: DepSource,
}

/// Where a dependency entry says its package is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DepSource {
    /// `path = "..."`, relative to the manifest that writes it; `package` is
    /// the `package = "..."` key (the entry is then a rename).
    Path {
        path: PathBuf,
        package: Option<String>,
    },
    /// `workspace = true`.
    Workspace,
    /// A version, a git source or a registry: not a package this analysis
    /// can see.
    Elsewhere,
}

/// A form in a manifest that the facts cannot take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ManifestIssue {
    /// A dependency entry that is not a version string or a table of known
    /// types.
    MalformedDependency { table: String, key: String },
    /// A field of a type the analyzer does not read it as.
    MalformedField { field: &'static str },
}

impl fmt::Display for ManifestIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedDependency { table, key } => {
                write!(f, "dependency `{key}` in [{table}] has an unexpected form")
            }
            Self::MalformedField { field } => write!(f, "`{field}` has an unexpected type"),
        }
    }
}

/// Reads the facts out of the text of a `Cargo.toml`.
///
/// A manifest that parses but writes a field in an unexpected form still
/// yields facts; the form is reported in [`ManifestFacts::issues`].
///
/// # Errors
///
/// Returns the parse error when `content` is not valid TOML.
pub(crate) fn parse(content: &str) -> Result<ManifestFacts, toml::de::Error> {
    let manifest: toml::Table = content.parse()?;
    let mut issues = Vec::new();
    let package = table_at(&manifest, "package")
        .map(|package| package_facts(&manifest, package, &mut issues));
    let workspace =
        table_at(&manifest, "workspace").map(|workspace| workspace_facts(workspace, &mut issues));
    Ok(ManifestFacts {
        package,
        workspace,
        issues,
    })
}

fn table_at<'t>(table: &'t toml::Table, key: &str) -> Option<&'t toml::Table> {
    table.get(key).and_then(Value::as_table)
}

fn package_facts(
    manifest: &toml::Table,
    package: &toml::Table,
    issues: &mut Vec<ManifestIssue>,
) -> PackageFacts {
    PackageFacts {
        name: string_field(package, "name", "package.name", issues),
        lib_name: table_at(manifest, "lib")
            .and_then(|lib| string_field(lib, "name", "lib.name", issues)),
        lib_path: lib_path_facts(
            table_at(manifest, "lib").and_then(|lib| lib.get("path")),
            issues,
        ),
        edition: edition_facts(package.get("edition"), issues),
        workspace: string_field(package, "workspace", "package.workspace", issues)
            .map(PathBuf::from),
        build: build_facts(package.get("build"), issues),
        deps: dependencies(manifest, issues),
    }
}

fn workspace_facts(workspace: &toml::Table, issues: &mut Vec<ManifestIssue>) -> WorkspaceFacts {
    let mut deps = Vec::new();
    if let Some(entries) = table_at(workspace, "dependencies") {
        collect_deps(
            DepTable::Normal,
            "workspace.dependencies",
            entries,
            &mut deps,
            issues,
        );
    }
    let edition = table_at(workspace, "package")
        .and_then(|package| string_field(package, "edition", "workspace.package.edition", issues));
    WorkspaceFacts { deps, edition }
}

/// A string field; a field of another type is an issue and reads as absent.
fn string_field(
    table: &toml::Table,
    key: &str,
    field: &'static str,
    issues: &mut Vec<ManifestIssue>,
) -> Option<String> {
    match table.get(key) {
        None => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => {
            issues.push(ManifestIssue::MalformedField { field });
            None
        }
    }
}

fn edition_facts(value: Option<&Value>, issues: &mut Vec<ManifestIssue>) -> EditionFacts {
    match value {
        None => EditionFacts::Absent,
        Some(Value::String(edition)) => EditionFacts::Written(edition.clone()),
        Some(Value::Table(table)) if table.get("workspace") == Some(&Value::Boolean(true)) => {
            EditionFacts::Inherited
        }
        Some(_) => {
            issues.push(ManifestIssue::MalformedField {
                field: "package.edition",
            });
            EditionFacts::Malformed
        }
    }
}

fn build_facts(value: Option<&Value>, issues: &mut Vec<ManifestIssue>) -> BuildFacts {
    match value {
        None | Some(Value::Boolean(true)) => BuildFacts::Default,
        Some(Value::Boolean(false)) => BuildFacts::Disabled,
        Some(Value::String(path)) => BuildFacts::Path(PathBuf::from(path)),
        Some(_) => {
            issues.push(ManifestIssue::MalformedField {
                field: "package.build",
            });
            BuildFacts::Malformed
        }
    }
}

fn lib_path_facts(value: Option<&Value>, issues: &mut Vec<ManifestIssue>) -> LibPathFacts {
    match value {
        None => LibPathFacts::Default,
        Some(Value::String(path)) => LibPathFacts::Path(PathBuf::from(path)),
        Some(_) => {
            issues.push(ManifestIssue::MalformedField { field: "lib.path" });
            LibPathFacts::Malformed
        }
    }
}

/// Every dependency entry of the manifest, `[target.*]` forms folded in.
fn dependencies(manifest: &toml::Table, issues: &mut Vec<ManifestIssue>) -> Vec<DepFacts> {
    let mut deps = Vec::new();
    for (table, section) in DEP_SECTIONS {
        if let Some(entries) = table_at(manifest, section) {
            collect_deps(table, section, entries, &mut deps, issues);
        }
        if let Some(targets) = table_at(manifest, "target") {
            for target in targets.values().filter_map(Value::as_table) {
                if let Some(entries) = table_at(target, section) {
                    collect_deps(table, section, entries, &mut deps, issues);
                }
            }
        }
    }
    deps
}

fn collect_deps(
    table: DepTable,
    section: &str,
    entries: &toml::Table,
    deps: &mut Vec<DepFacts>,
    issues: &mut Vec<ManifestIssue>,
) {
    for (key, value) in entries {
        match dep_source(value) {
            Some(source) => deps.push(DepFacts {
                table,
                key: key.clone(),
                source,
            }),
            None => issues.push(ManifestIssue::MalformedDependency {
                table: section.to_string(),
                key: key.clone(),
            }),
        }
    }
}

/// Where an entry says its package is; `None` for a form that is neither a
/// version string nor a table of the known types.
fn dep_source(value: &Value) -> Option<DepSource> {
    let table = match value {
        Value::String(_) => return Some(DepSource::Elsewhere),
        Value::Table(table) => table,
        _ => return None,
    };
    match table.get("workspace") {
        None => {}
        Some(Value::Boolean(true)) => return Some(DepSource::Workspace),
        Some(_) => return None,
    }
    let package = match table.get("package") {
        None => None,
        Some(Value::String(package)) => Some(package.clone()),
        Some(_) => return None,
    };
    match table.get("path") {
        None => Some(DepSource::Elsewhere),
        Some(Value::String(path)) => Some(DepSource::Path {
            path: PathBuf::from(path),
            package,
        }),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(content: &str) -> ManifestFacts {
        parse(content).expect("test manifest should parse")
    }

    fn package(content: &str) -> PackageFacts {
        facts(content).package.expect("test manifest has a package")
    }

    // ── what declares a package (was `manifest_declares_package`) ──

    #[test]
    fn manifest_with_package_declares_one() {
        assert!(facts("[package]\nname = \"a\"\n").package.is_some());
    }

    #[test]
    fn manifest_with_package_and_workspace_declares_one() {
        let content = "[package]\nname = \"a\"\n\n[workspace]\nmembers = [\"crates/*\"]\n";
        let facts = facts(content);
        assert!(facts.package.is_some());
        assert!(facts.workspace.is_some());
    }

    #[test]
    fn virtual_manifest_declares_none() {
        let facts = facts("[workspace]\nmembers = [\"crates/*\"]\n");
        assert!(facts.package.is_none());
        assert!(facts.workspace.is_some());
    }

    #[test]
    fn invalid_manifest_is_an_error() {
        assert!(parse("[package\nname =").is_err());
    }

    // ── the shape of dependencies ──

    #[test]
    fn dependency_forms_are_told_apart() {
        let package = package(
            "[package]\nname = \"a\"\n\n[dependencies]\n\
             plain = \"1\"\n\
             local = { path = \"../local\" }\n\
             renamed = { package = \"real-name\", path = \"../real\" }\n\
             shared = { workspace = true }\n\
             git = { git = \"https://example.com/x\" }\n",
        );
        let source = |key: &str| {
            package
                .deps
                .iter()
                .find(|dep| dep.key == key)
                .map(|dep| dep.source.clone())
                .expect("entry is there")
        };

        assert_eq!(source("plain"), DepSource::Elsewhere);
        assert_eq!(
            source("local"),
            DepSource::Path {
                path: PathBuf::from("../local"),
                package: None
            }
        );
        assert_eq!(
            source("renamed"),
            DepSource::Path {
                path: PathBuf::from("../real"),
                package: Some("real-name".to_string())
            }
        );
        assert_eq!(source("shared"), DepSource::Workspace);
        assert_eq!(source("git"), DepSource::Elsewhere);
    }

    #[test]
    fn dependency_tables_and_target_forms_are_folded() {
        let package = package(
            "[package]\nname = \"a\"\n\n\
             [dependencies]\nn = { path = \"../n\" }\n\n\
             [dev-dependencies]\nd = { path = \"../d\" }\n\n\
             [build-dependencies]\nb = { path = \"../b\" }\n\n\
             [target.'cfg(windows)'.dependencies]\nw = { path = \"../w\" }\n\n\
             [target.'cfg(unix)'.dev-dependencies]\nu = { path = \"../u\" }\n",
        );
        let table_of = |key: &str| {
            package
                .deps
                .iter()
                .find(|dep| dep.key == key)
                .map(|dep| dep.table)
                .expect("entry is there")
        };

        assert_eq!(table_of("n"), DepTable::Normal);
        assert_eq!(table_of("d"), DepTable::Dev);
        assert_eq!(table_of("b"), DepTable::Build);
        assert_eq!(table_of("w"), DepTable::Normal);
        assert_eq!(table_of("u"), DepTable::Dev);
    }

    #[test]
    fn a_path_that_is_not_a_string_is_an_issue_and_no_entry() {
        let facts =
            facts("[package]\nname = \"a\"\n\n[dependencies]\nbad = { path = 1 }\nbare = 3\n");
        let package = facts.package.expect("package");

        assert!(package.deps.is_empty());
        assert_eq!(
            facts.issues,
            [
                ManifestIssue::MalformedDependency {
                    table: "dependencies".to_string(),
                    key: "bad".to_string()
                },
                ManifestIssue::MalformedDependency {
                    table: "dependencies".to_string(),
                    key: "bare".to_string()
                },
            ]
        );
    }

    // ── fields of another type ──

    #[test]
    fn fields_of_the_wrong_type_are_issues_and_read_as_absent() {
        let facts = facts(
            "[package]\nname = 1\nedition = 2021\nbuild = 5\nworkspace = true\n\n[lib]\nname = []\n",
        );
        let package = facts.package.expect("package");

        assert_eq!(package.name, None);
        assert_eq!(package.lib_name, None);
        assert_eq!(package.edition, EditionFacts::Malformed);
        assert_eq!(package.build, BuildFacts::Malformed);
        assert_eq!(package.workspace, None);
        let fields: Vec<&str> = facts
            .issues
            .iter()
            .map(|issue| match issue {
                ManifestIssue::MalformedField { field } => *field,
                ManifestIssue::MalformedDependency { .. } => "dependency",
            })
            .collect();
        for expected in [
            "package.name",
            "package.edition",
            "package.build",
            "package.workspace",
            "lib.name",
        ] {
            assert!(fields.contains(&expected), "{expected} in {fields:?}");
        }
    }

    #[test]
    fn lib_path_is_read_as_written() {
        let lib_path = |text: &str| {
            let facts = facts(&format!("[package]\nname = \"a\"\n{text}"));
            assert!(facts.issues.is_empty(), "{:?}", facts.issues);
            facts.package.expect("package").lib_path
        };

        assert_eq!(lib_path(""), LibPathFacts::Default);
        assert_eq!(
            lib_path("[lib]\nname = \"a\"\n"),
            LibPathFacts::Default,
            "a `[lib]` table without a path"
        );
        assert_eq!(
            lib_path("[lib]\npath = \"lib/lib.rs\"\n"),
            LibPathFacts::Path(PathBuf::from("lib/lib.rs"))
        );
    }

    #[test]
    fn lib_path_that_is_not_a_string_is_an_issue() {
        let facts = facts("[package]\nname = \"a\"\n\n[lib]\npath = 3\n");

        assert_eq!(
            facts.package.expect("package").lib_path,
            LibPathFacts::Malformed
        );
        assert_eq!(
            facts.issues,
            [ManifestIssue::MalformedField { field: "lib.path" }]
        );
    }

    #[test]
    fn edition_and_build_forms() {
        let edition = |text: &str| package(&format!("[package]\nname = \"a\"\n{text}")).edition;
        assert_eq!(edition(""), EditionFacts::Absent);
        assert_eq!(
            edition("edition = \"2021\""),
            EditionFacts::Written("2021".to_string())
        );
        assert_eq!(
            edition("edition = { workspace = true }"),
            EditionFacts::Inherited
        );

        let build = |text: &str| package(&format!("[package]\nname = \"a\"\n{text}")).build;
        assert_eq!(build(""), BuildFacts::Default);
        assert_eq!(build("build = true"), BuildFacts::Default);
        assert_eq!(build("build = false"), BuildFacts::Disabled);
        assert_eq!(
            build("build = \"gen/build.rs\""),
            BuildFacts::Path(PathBuf::from("gen/build.rs"))
        );
    }

    #[test]
    fn workspace_table_gives_dependencies_and_edition() {
        let facts = facts(
            "[workspace]\nmembers = [\"crates/*\"]\n\n\
             [workspace.package]\nedition = \"2021\"\n\n\
             [workspace.dependencies]\nshared = { path = \"crates/shared\" }\n",
        );
        let workspace = facts.workspace.expect("workspace");

        assert_eq!(workspace.edition.as_deref(), Some("2021"));
        assert_eq!(workspace.deps.len(), 1);
        assert_eq!(workspace.deps[0].key, "shared");
    }
}
