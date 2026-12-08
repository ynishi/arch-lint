//! Context types for rule execution.

use crate::declarative::graph::ScopeGraph;
use crate::packages::{conventional_role, ModulePath, PackageRef, Packages, PathOrigin};
use std::path::{Path, PathBuf};

/// Context provided to per-file rules.
///
/// Contains metadata about the file being analyzed that rules can use
/// to make context-aware decisions (e.g., skip checks in test files).
///
/// `#[non_exhaustive]`: fields stay `pub` for read access, but construct one
/// with [`FileContext::new`], not a struct literal, so a future field
/// addition is not a breaking change.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FileContext<'a> {
    /// Absolute path to the file.
    pub path: &'a Path,
    /// File contents as a string.
    pub content: &'a str,
    /// Whether this file is detected as a test file.
    pub is_test: bool,
    /// Module path from the crate root of the package the file belongs to
    /// (e.g., `["crate", "module", "submodule"]`; `["crate"]` for the crate
    /// root file itself).
    ///
    /// For a package whose library is in `src/` (the default, or a `[lib] path`
    /// in `src/`): `src/foo/bar.rs` is `["crate", "foo", "bar"]` and
    /// `src/foo/mod.rs` is `["crate", "foo"]`; `src/lib.rs` and `src/main.rs`
    /// are the crate root, while a nested `src/foo/lib.rs` is the module
    /// `foo::lib`. When `[lib] path` puts the library elsewhere, the paths are
    /// relative to the directory of its crate root file: with
    /// `[lib] path = "lib/lib.rs"`, `lib/domain/mod.rs` is
    /// `["crate", "domain"]`.
    ///
    /// Empty means no crate-relative module path can be determined: the file
    /// is not a module of the library. It is outside the library's directory,
    /// under `src/bin/`, or the build script, each of which is its own crate
    /// root; and when the library is not in `src/`, a file under `src/`
    /// (`src/main.rs` included) is one of a binary. See
    /// [`FileContext::crate_module`].
    pub module_path: Vec<String>,
    /// Path relative to the project root.
    pub relative_path: PathBuf,
    /// The package the file belongs to; `None` when no package found under
    /// the project root contains it.
    package: Option<PackageRef<'a>>,
}

impl<'a> FileContext<'a> {
    /// Creates a new file context.
    ///
    /// The file is taken to belong to the package at `root`, so
    /// [`FileContext::crate_root`] is empty and [`FileContext::module_path`]
    /// is computed from the path relative to `root`. The analyzer places the
    /// file in the package it actually belongs to when it runs the rules.
    #[must_use]
    pub fn new(path: &'a Path, content: &'a str, root: &Path) -> Self {
        let is_test = Self::detect_test_file(path);
        let relative_path = path
            .strip_prefix(root)
            .map_or_else(|_| path.to_path_buf(), Path::to_path_buf);
        let module_path = flatten(conventional_role(&relative_path).module_path());

        Self {
            path,
            content,
            is_test,
            module_path,
            relative_path,
            package: None,
        }
    }

    /// Places the file in the package `packages` finds for it and recomputes
    /// [`FileContext::module_path`] relative to that package.
    #[must_use]
    pub(crate) fn with_packages(mut self, packages: &'a Packages) -> Self {
        self.package = packages.package_for(&self.relative_path);
        if let Some(package) = self.package {
            self.module_path = flatten(package.role_of(&self.relative_path).module_path());
        }
        self
    }

    /// Where the paths of this file start from: the package and target it is
    /// part of, or the analyzer root when it is in no package.
    #[must_use]
    pub(crate) fn path_origin(&self) -> PathOrigin<'a> {
        match self.package {
            Some(package) => PathOrigin::Package {
                package,
                target: package.target_of(&self.relative_path),
            },
            None => PathOrigin::Dir(Path::new("")),
        }
    }

    /// Directory of the package the file belongs to, relative to the project
    /// root; empty when the package is the project root itself (or the file
    /// belongs to no package found under it).
    #[must_use]
    pub fn crate_root(&self) -> &Path {
        self.path_origin().crate_root()
    }

    /// [`FileContext::module_path`] without the leading `crate`, e.g.
    /// `["foo", "bar"]` for `crate::foo::bar`; empty for the crate root file.
    ///
    /// `None` when the file has no crate-relative module path (see
    /// [`FileContext::module_path`]).
    #[must_use]
    pub fn crate_module(&self) -> Option<&[String]> {
        self.module_path.split_first().map(|(_, module)| module)
    }

    /// Detects if a file is a test file based on path conventions.
    fn detect_test_file(path: &Path) -> bool {
        // Check path components for test directories
        for component in path.components() {
            if let std::path::Component::Normal(s) = component {
                let s = s.to_string_lossy();
                if s == "tests" || s == "test" || s == "benches" {
                    return true;
                }
            }
        }

        // Check file name patterns
        if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
            if file_name.ends_with("_test.rs")
                || file_name.ends_with("_tests.rs")
                || file_name.starts_with("test_")
                || file_name == "tests.rs"
            {
                return true;
            }
        }

        false
    }

    /// The module path of the file at `relative_path` within the package at
    /// `crate_root` (both relative to the project root), for a package that
    /// writes no `[lib] path`: what `conventional_role` says it is, flattened.
    #[cfg(test)]
    fn compute_module_path(relative_path: &Path, crate_root: &Path) -> Vec<String> {
        let in_crate = relative_path
            .strip_prefix(crate_root)
            .unwrap_or(relative_path);
        flatten(conventional_role(in_crate).module_path())
    }

    /// Calculates byte offset for a given line and column.
    ///
    /// # Arguments
    ///
    /// * `line` - 1-indexed line number
    /// * `column` - 1-indexed column number
    ///
    /// # Returns
    ///
    /// Byte offset from the start of the file, or 0 if out of bounds.
    #[must_use]
    pub fn offset_for(&self, line: usize, column: usize) -> usize {
        if line == 0 {
            return 0;
        }

        let mut offset = 0;
        for (i, line_content) in self.content.lines().enumerate() {
            if i + 1 == line {
                return offset + column.saturating_sub(1);
            }
            offset += line_content.len() + 1; // +1 for newline
        }

        offset
    }
}

/// The module path as [`FileContext::module_path`] has it: `crate` and then
/// the segments; empty when the file has no module path.
fn flatten(module: Option<ModulePath>) -> Vec<String> {
    module.map_or_else(Vec::new, |module| {
        let mut path = vec!["crate".to_string()];
        path.extend(module.into_segments());
        path
    })
}

/// Context provided to project-wide rules.
///
/// Contains information about the project being analyzed: the files the
/// analyzer discovered and the [`ScopeGraph`] it collected while running the
/// per-file rules. The graph is empty when the analyzer was built without a
/// declarative config (see
/// [`AnalyzerBuilder::declarative`](crate::AnalyzerBuilder::declarative)) or
/// the config declares no `[[scopes]]`.
///
/// `#[non_exhaustive]`: fields stay `pub` for read access, but construct one
/// with [`ProjectContext::new`] and the `with_*` builders, not a struct
/// literal, so a future field addition is not a breaking change.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ProjectContext<'a> {
    /// Root directory of the project.
    pub root: &'a Path,
    /// List of all Rust source files in the project.
    pub source_files: Vec<PathBuf>,
    /// List of Cargo.toml files found.
    pub cargo_files: Vec<PathBuf>,
    /// Dependency graph between the declared scopes.
    pub scope_graph: ScopeGraph,
}

impl<'a> ProjectContext<'a> {
    /// Creates a new project context.
    #[must_use]
    pub fn new(root: &'a Path) -> Self {
        Self {
            root,
            source_files: Vec::new(),
            cargo_files: Vec::new(),
            scope_graph: ScopeGraph::new(),
        }
    }

    /// Sets the scope dependency graph.
    #[must_use]
    pub fn with_scope_graph(mut self, graph: ScopeGraph) -> Self {
        self.scope_graph = graph;
        self
    }

    /// Returns the scope dependency graph collected for this project.
    #[must_use]
    pub fn scope_graph(&self) -> &ScopeGraph {
        &self.scope_graph
    }

    /// Sets the list of source files.
    #[must_use]
    pub fn with_source_files(mut self, files: Vec<PathBuf>) -> Self {
        self.source_files = files;
        self
    }

    /// Sets the list of Cargo.toml files.
    #[must_use]
    pub fn with_cargo_files(mut self, files: Vec<PathBuf>) -> Self {
        self.cargo_files = files;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_test_file() {
        assert!(FileContext::detect_test_file(Path::new("src/tests/foo.rs")));
        assert!(FileContext::detect_test_file(Path::new(
            "tests/integration.rs"
        )));
        assert!(FileContext::detect_test_file(Path::new("src/foo_test.rs")));
        assert!(FileContext::detect_test_file(Path::new("src/test_foo.rs")));
        assert!(!FileContext::detect_test_file(Path::new("src/foo.rs")));
        assert!(!FileContext::detect_test_file(Path::new("src/lib.rs")));
    }

    fn module_path(relative_path: &str, crate_root: &str) -> Vec<String> {
        FileContext::compute_module_path(Path::new(relative_path), Path::new(crate_root))
    }

    #[test]
    fn test_module_path() {
        assert_eq!(
            module_path("src/foo/bar.rs", ""),
            vec!["crate", "foo", "bar"]
        );
        assert_eq!(module_path("src/foo/mod.rs", ""), vec!["crate", "foo"]);
        assert_eq!(
            module_path("src/domain/mod.rs", ""),
            vec!["crate", "domain"]
        );
    }

    #[test]
    fn test_module_path_crate_root_files() {
        assert_eq!(module_path("src/lib.rs", ""), vec!["crate"]);
        assert_eq!(module_path("src/main.rs", ""), vec!["crate"]);
    }

    /// `lib` / `main` are only the crate root when they are the *only*
    /// segment; a nested file genuinely named `lib.rs` / `main.rs` is a
    /// submodule and keeps its segment.
    #[test]
    fn test_module_path_nested_lib_and_main_keep_their_segment() {
        assert_eq!(
            module_path("src/foo/lib.rs", ""),
            vec!["crate", "foo", "lib"]
        );
        assert_eq!(
            module_path("src/cli/main.rs", ""),
            vec!["crate", "cli", "main"]
        );
    }

    #[test]
    fn test_module_path_outside_src_is_empty() {
        assert!(module_path("test.rs", "").is_empty());
        assert!(module_path("tests/x.rs", "").is_empty());
        assert!(module_path("benches/b.rs", "").is_empty());
        assert!(module_path("build.rs", "").is_empty());
    }

    #[test]
    fn test_module_path_src_bin_is_empty() {
        assert!(module_path("src/bin/foo.rs", "").is_empty());
        assert!(module_path("src/bin/foo/main.rs", "").is_empty());
    }

    #[test]
    fn test_module_path_is_relative_to_the_crate_root() {
        assert_eq!(
            module_path("crates/a/src/foo/bar.rs", "crates/a"),
            vec!["crate", "foo", "bar"]
        );
        assert_eq!(
            module_path("crates/a/src/foo/mod.rs", "crates/a"),
            vec!["crate", "foo"]
        );
        assert_eq!(
            module_path("crates/a/src/lib.rs", "crates/a"),
            vec!["crate"]
        );
        assert!(module_path("crates/a/tests/it.rs", "crates/a").is_empty());
        assert!(module_path("crates/a/src/bin/x.rs", "crates/a").is_empty());
        // Without the crate root the same path is outside `src/`.
        assert!(module_path("crates/a/src/foo/bar.rs", "").is_empty());
    }

    #[test]
    fn test_with_packages_recomputes_the_module_path() {
        let manifest = crate::manifest::parse("[package]\nname = \"a\"\n").expect("manifest");
        let packages = Packages::link(&[(PathBuf::from("crates/a"), manifest)]).packages;
        let path = Path::new("/ws/crates/a/src/domain/mod.rs");
        let ctx = FileContext::new(path, "", Path::new("/ws"));
        assert!(ctx.module_path.is_empty());
        assert_eq!(ctx.crate_root(), Path::new(""));

        let ctx = ctx.with_packages(&packages);
        assert_eq!(ctx.crate_root(), Path::new("crates/a"));
        assert_eq!(ctx.module_path, vec!["crate", "domain"]);
        assert_eq!(
            ctx.crate_module().map(<[String]>::to_vec),
            Some(vec!["domain".to_string()])
        );
    }

    #[test]
    fn module_path_follows_lib_path() {
        let manifest =
            crate::manifest::parse("[package]\nname = \"a\"\n\n[lib]\npath = \"lib/lib.rs\"\n")
                .expect("manifest");
        let packages = Packages::link(&[(PathBuf::from("crates/a"), manifest)]).packages;
        let module_path = |path: &str| {
            FileContext::new(Path::new(path), "", Path::new("/ws"))
                .with_packages(&packages)
                .module_path
        };

        assert_eq!(
            module_path("/ws/crates/a/lib/domain/mod.rs"),
            vec!["crate", "domain"]
        );
        assert!(module_path("/ws/crates/a/src/main.rs").is_empty());
    }

    #[test]
    fn test_crate_module() {
        let ctx = crate::test_utils::file_ctx("src/lib.rs", "", false);
        assert_eq!(ctx.crate_module(), Some(&[][..]));
        let ctx = crate::test_utils::file_ctx("test.rs", "", false);
        assert_eq!(ctx.crate_module(), None);
    }

    #[test]
    fn test_offset_calculation() {
        let content = "line1\nline2\nline3";
        let ctx = crate::test_utils::file_ctx("test.rs", content, false);

        assert_eq!(ctx.offset_for(1, 1), 0); // Start of line 1
        assert_eq!(ctx.offset_for(2, 1), 6); // Start of line 2
        assert_eq!(ctx.offset_for(2, 3), 8); // "ne" in line2
    }
}
