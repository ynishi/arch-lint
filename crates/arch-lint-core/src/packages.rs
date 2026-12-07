//! The packages of the analyzed project, and the names they give each other.
//!
//! A file's `crate::`, `self::` and `super::` paths are relative to the package
//! it belongs to, not to the analyzer root: in a Cargo workspace analyzed from
//! its root, `crate::app` inside `crates/foo/src/domain/mod.rs` names
//! `crates/foo/src/app`. A path that starts with another name may name another
//! package: `app_infra::db::connect()` in a package that depends on
//! `app-infra`. [`Packages`] holds what is needed to answer both: which package
//! a file belongs to, which target of it the file is, and which package a name
//! stands for in that target.
//!
//! This module is pure. It is built by [`Packages::link`] from the facts
//! `manifest::parse` read out of each `Cargo.toml`, so every decision about
//! the Cargo rules (what a crate is called in code, which dependencies a target
//! sees, which edition is followed) is made here and tested without a file
//! system. The analyzer does the reading and logs the [`LinkNote`]s.
//!
//! Every directory is relative to the analyzer root; the empty path stands for
//! the root itself.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::manifest::{
    BuildFacts, DepFacts, DepSource, DepTable, EditionFacts, ManifestFacts, ManifestIssue,
    PackageFacts, WorkspaceFacts,
};

/// The directory of a package that holds its library's modules: the one owner
/// of the `src` convention. A `[lib] path` override is not read.
pub(crate) const SOURCE_DIR: &str = "src";

/// The directories of a package whose files are targets that also see
/// `[dev-dependencies]`.
const DEV_DIRS: [&str; 3] = ["tests", "examples", "benches"];

/// The build script Cargo looks for when `package.build` is not written.
const DEFAULT_BUILD_SCRIPT: &str = "build.rs";

/// What a crate is called in code: the name of a library, or the key of a
/// renamed dependency, with `-` written as `_` (the one place that is done).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct CrateName(String);

impl CrateName {
    pub(crate) fn new(raw: &str) -> Self {
        Self(raw.replace('-', "_"))
    }
}

impl fmt::Display for CrateName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Which crate of a package a file is part of, which decides the dependency
/// table the names in it are looked up in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// The library and the binaries under `src/`: `[dependencies]`.
    Source,
    /// `tests/`, `examples/` and `benches/`: `[dependencies]` and
    /// `[dev-dependencies]`.
    Dev,
    /// The build script: `[build-dependencies]`.
    Build,
    /// Any other file: no dependency table.
    Other,
}

/// The edition of a package, as far as it decides whether a path that starts
/// with a crate name is read as one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edition {
    /// A use path cannot start with an extern prelude name.
    Rust2015,
    /// 2018 and later.
    Rust2018OrLater,
}

impl Edition {
    fn of(written: &str) -> Self {
        if written == "2015" {
            Self::Rust2015
        } else {
            Self::Rust2018OrLater
        }
    }
}

/// Where a package's build script is, if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BuildScript {
    /// The script, relative to the package directory.
    At(PathBuf),
    /// `build = false`, or a path that leaves the package.
    None,
}

impl BuildScript {
    fn of(build: &BuildFacts) -> Self {
        match build {
            BuildFacts::Default | BuildFacts::Malformed => {
                Self::At(PathBuf::from(DEFAULT_BUILD_SCRIPT))
            }
            BuildFacts::Disabled => Self::None,
            BuildFacts::Path(path) => normalize(path).map_or(Self::None, Self::At),
        }
    }

    fn is_at(&self, path: &Path) -> bool {
        matches!(self, Self::At(script) if script.as_path() == path)
    }
}

/// The crates a target of a package can name, by the name they have in code.
type Externs = HashMap<CrateName, usize>;

#[derive(Debug)]
struct Package {
    dir: PathBuf,
    edition: Edition,
    build: BuildScript,
    /// What `TargetKind::Source` sees.
    source: Externs,
    /// What `TargetKind::Dev` sees.
    dev: Externs,
    /// What `TargetKind::Build` sees.
    build_deps: Externs,
}

/// The packages found under the analyzer root.
///
/// A directory is a package when its `Cargo.toml` has a `[package]` table; a
/// virtual manifest (`[workspace]` only) is not one.
#[derive(Debug, Default)]
pub(crate) struct Packages {
    packages: Vec<Package>,
    by_dir: HashMap<PathBuf, usize>,
}

/// The packages, and what was noticed while linking them.
#[derive(Debug)]
pub(crate) struct Linked {
    pub(crate) packages: Packages,
    pub(crate) notes: Vec<LinkNote>,
}

impl Packages {
    /// Links the manifests of a project into its packages.
    ///
    /// `manifests` are the facts of each `Cargo.toml` found, with the
    /// directory it is in, relative to the analyzer root.
    ///
    /// A dependency that cannot be followed is left out, and the reason is a
    /// note: the package is then not found by that name.
    pub(crate) fn link(manifests: &[(PathBuf, ManifestFacts)]) -> Linked {
        Linker::new(manifests).run()
    }

    /// The package `relative_path` (relative to the analyzer root) belongs to:
    /// the one with the longest directory that is an ancestor of it.
    ///
    /// Matching is by path component, so a package at `crates/x` does not
    /// contain `crates/x-core/src/a.rs`. `None` when no package contains the
    /// file.
    ///
    /// Walks the ancestors of `relative_path` from the nearest one, so the
    /// cost is the path's depth, not the number of packages.
    pub(crate) fn package_for(&self, relative_path: &Path) -> Option<PackageRef<'_>> {
        relative_path
            .ancestors()
            .skip(1)
            .find_map(|ancestor| self.by_dir.get(ancestor))
            .map(|&index| PackageRef {
                packages: self,
                index,
            })
    }
}

/// One package of a [`Packages`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct PackageRef<'p> {
    packages: &'p Packages,
    index: usize,
}

impl PartialEq for PackageRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.packages, other.packages) && self.index == other.index
    }
}

impl Eq for PackageRef<'_> {}

impl<'p> PackageRef<'p> {
    fn package(self) -> &'p Package {
        &self.packages.packages[self.index]
    }

    /// The directory of the package, relative to the analyzer root; empty when
    /// the package is the analyzer root itself.
    pub(crate) fn dir(self) -> &'p Path {
        &self.package().dir
    }

    /// Which target of the package the file at `relative_path` (relative to the
    /// analyzer root) is part of.
    ///
    /// - the build script: [`TargetKind::Build`], wherever it is (a
    ///   `build = "src/build.rs"` is the build script, not part of `src/`)
    /// - under `src/`: [`TargetKind::Source`]
    /// - under `tests/`, `examples/` or `benches/`: [`TargetKind::Dev`]
    /// - anything else (the build script of `build = false` included):
    ///   [`TargetKind::Other`]
    pub(crate) fn target_of(self, relative_path: &Path) -> TargetKind {
        let package = self.package();
        let in_package = relative_path
            .strip_prefix(&package.dir)
            .unwrap_or(relative_path);
        if package.build.is_at(in_package) {
            return TargetKind::Build;
        }
        let first = in_package
            .components()
            .next()
            .and_then(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            });
        match first {
            Some(SOURCE_DIR) => TargetKind::Source,
            Some(dir) if DEV_DIRS.contains(&dir) => TargetKind::Dev,
            _ => TargetKind::Other,
        }
    }

    /// What `name` stands for in a `target` of this package: the package a
    /// dependency of that target of this name is, or why none is.
    pub(crate) fn extern_crate(self, target: TargetKind, name: &str) -> ExternLookup<'p> {
        let package = self.package();
        if package.edition == Edition::Rust2015 {
            return ExternLookup::EditionNotFollowed;
        }
        let table = match target {
            TargetKind::Source => &package.source,
            TargetKind::Dev => &package.dev,
            TargetKind::Build => &package.build_deps,
            TargetKind::Other => return ExternLookup::NotADependency,
        };
        match table.get(&CrateName::new(name)) {
            Some(&index) => ExternLookup::Crate(PackageRef {
                packages: self.packages,
                index,
            }),
            None => ExternLookup::NotADependency,
        }
    }
}

/// What a name that is taken to be an extern crate stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExternLookup<'p> {
    /// A package of the project the target depends on by that name.
    Crate(PackageRef<'p>),
    /// Nothing the target depends on has that name, or the dependency is not
    /// one this analysis can see (a version, a git source, a path outside the
    /// root).
    NotADependency,
    /// The package is of edition 2015, whose use paths do not start with an
    /// extern prelude name.
    EditionNotFollowed,
}

/// Where a path of a file starts from: the package and target the file is in,
/// or just a directory when it is in no package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathOrigin<'p> {
    Package {
        package: PackageRef<'p>,
        target: TargetKind,
    },
    /// A file in no package found under the root, taken to be in the crate at
    /// this directory.
    Dir(&'p Path),
}

#[cfg(test)]
impl<'p> From<&'p Path> for PathOrigin<'p> {
    fn from(dir: &'p Path) -> Self {
        Self::Dir(dir)
    }
}

impl<'p> PathOrigin<'p> {
    /// The directory `crate::` paths are resolved against: the package's, or
    /// the directory of the file's origin when it is in no package (the one
    /// place "no package" means the analyzer root).
    pub(crate) fn crate_root(self) -> &'p Path {
        match self {
            Self::Package { package, .. } => package.dir(),
            Self::Dir(dir) => dir,
        }
    }

    /// What `name` stands for as an extern crate here. A file in no package
    /// depends on nothing.
    pub(crate) fn extern_crate(self, name: &str) -> ExternLookup<'p> {
        match self {
            Self::Package { package, target } => package.extern_crate(target, name),
            Self::Dir(_) => ExternLookup::NotADependency,
        }
    }
}

/// How loudly a [`LinkNote`] is said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NoteLevel {
    Warn,
    Debug,
}

/// Something noticed while linking: a dependency or a manifest that could not
/// be followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkNote {
    /// The `path` of a dependency leads outside the analyzer root.
    PathOutsideRoot { dir: PathBuf, key: String },
    /// No workspace manifest is seen for a package that needs one
    /// (`workspace = true`, or an inherited edition).
    WorkspaceRootNotSeen { dir: PathBuf },
    /// `package.workspace` points at a manifest with no `[workspace]` table.
    WorkspaceRootNotAManifest { dir: PathBuf, workspace: PathBuf },
    /// `workspace = true`, and the workspace has no such entry.
    NotInWorkspaceDependencies { dir: PathBuf, key: String },
    /// `edition.workspace = true`, and the workspace has no edition.
    EditionNotInWorkspace { dir: PathBuf },
    /// The `path` of a dependency is not a package among the manifests seen.
    PathNotAPackage {
        dir: PathBuf,
        key: String,
        target: PathBuf,
    },
    /// Two dependencies of one table are called the same in code but are
    /// different packages.
    AmbiguousName { dir: PathBuf, name: CrateName },
    /// A dependency without `package = ".."` whose package has no name.
    MissingName { dir: PathBuf, key: String },
    /// A form in a manifest the facts cannot take.
    Manifest { dir: PathBuf, issue: ManifestIssue },
}

impl LinkNote {
    /// How loudly the note is said: the one place that decides it.
    ///
    /// A situation that follows from where the analysis was started (a path or
    /// a workspace root outside the root) is `Debug`; one that is the
    /// manifest's own doing is `Warn`.
    pub(crate) fn level(&self) -> NoteLevel {
        match self {
            Self::PathOutsideRoot { .. } | Self::WorkspaceRootNotSeen { .. } => NoteLevel::Debug,
            Self::WorkspaceRootNotAManifest { .. }
            | Self::NotInWorkspaceDependencies { .. }
            | Self::EditionNotInWorkspace { .. }
            | Self::PathNotAPackage { .. }
            | Self::AmbiguousName { .. }
            | Self::MissingName { .. }
            | Self::Manifest { .. } => NoteLevel::Warn,
        }
    }
}

impl fmt::Display for LinkNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PathOutsideRoot { dir, key } => write!(
                f,
                "{}: the path of dependency `{key}` leads outside the analyzer root, \
                 so it is not followed",
                manifest_of(dir)
            ),
            Self::WorkspaceRootNotSeen { dir } => write!(
                f,
                "{}: no workspace manifest is seen for it, so its `workspace = true` \
                 entries and an inherited edition are not followed",
                manifest_of(dir)
            ),
            Self::WorkspaceRootNotAManifest { dir, workspace } => write!(
                f,
                "{}: `package.workspace` names `{}`, whose Cargo.toml has no [workspace] table",
                manifest_of(dir),
                workspace.display()
            ),
            Self::NotInWorkspaceDependencies { dir, key } => write!(
                f,
                "{}: dependency `{key}` is `workspace = true`, but [workspace.dependencies] \
                 has no such entry",
                manifest_of(dir)
            ),
            Self::EditionNotInWorkspace { dir } => write!(
                f,
                "{}: `edition.workspace = true`, but the workspace has no \
                 [workspace.package] edition",
                manifest_of(dir)
            ),
            Self::PathNotAPackage { dir, key, target } => write!(
                f,
                "{}: dependency `{key}` has the path `{}`, which is not a package among \
                 the manifests analyzed",
                manifest_of(dir),
                target.display()
            ),
            Self::AmbiguousName { dir, name } => write!(
                f,
                "{}: `{name}` is the name of more than one dependency, so it is not followed",
                manifest_of(dir)
            ),
            Self::MissingName { dir, key } => write!(
                f,
                "{}: dependency `{key}` has no library name to be called by, so it is not followed",
                manifest_of(dir)
            ),
            Self::Manifest { dir, issue } => write!(f, "{}: {issue}", manifest_of(dir)),
        }
    }
}

/// The manifest of the package in `dir`, as a path for a message.
fn manifest_of(dir: &Path) -> String {
    dir.join("Cargo.toml").display().to_string()
}

/// A path with its `.` and `..` components resolved lexically; `None` when it
/// leaves the directory it started from, or is absolute.
fn normalize(path: &Path) -> Option<PathBuf> {
    let mut parts: Vec<&OsStr> = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(part) => parts.push(part),
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.into_iter().collect())
}

/// The workspace manifest a package inherits from.
#[derive(Clone, Copy)]
struct WorkspaceRef<'m> {
    dir: &'m Path,
    facts: &'m WorkspaceFacts,
}

/// A dependency entry that was followed to a package.
struct Resolved {
    name: CrateName,
    target: usize,
}

/// The candidates for each name of one dependency table, before a name that is
/// ambiguous is dropped.
type Candidates = BTreeMap<CrateName, BTreeSet<usize>>;

#[derive(Default)]
struct Tables {
    source: Candidates,
    dev: Candidates,
    build: Candidates,
}

impl Tables {
    fn add(&mut self, table: DepTable, resolved: &Resolved) {
        let put = |candidates: &mut Candidates| {
            candidates
                .entry(resolved.name.clone())
                .or_default()
                .insert(resolved.target);
        };
        match table {
            DepTable::Normal => {
                put(&mut self.source);
                put(&mut self.dev);
            }
            DepTable::Dev => put(&mut self.dev),
            DepTable::Build => put(&mut self.build),
        }
    }
}

/// The state of one `link`.
struct Linker<'m> {
    manifests: &'m [(PathBuf, ManifestFacts)],
    /// The directory of each package, to its index.
    by_dir: HashMap<PathBuf, usize>,
    /// Every package, in index order, with its directory.
    facts: Vec<(&'m Path, &'m PackageFacts)>,
    /// The manifests with a `[workspace]` table, by directory.
    workspaces: HashMap<PathBuf, WorkspaceRef<'m>>,
    /// The directory of every manifest.
    seen: HashSet<PathBuf>,
    notes: Vec<LinkNote>,
}

impl<'m> Linker<'m> {
    fn new(manifests: &'m [(PathBuf, ManifestFacts)]) -> Self {
        Self {
            manifests,
            by_dir: HashMap::new(),
            facts: Vec::new(),
            workspaces: HashMap::new(),
            seen: HashSet::new(),
            notes: Vec::new(),
        }
    }

    /// Notes something once, however many entries lead to it.
    fn note(&mut self, note: LinkNote) {
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn run(mut self) -> Linked {
        for (dir, facts) in self.manifests {
            for issue in &facts.issues {
                self.note(LinkNote::Manifest {
                    dir: dir.clone(),
                    issue: issue.clone(),
                });
            }
            self.seen.insert(dir.clone());
            if let Some(workspace) = &facts.workspace {
                self.workspaces.insert(
                    dir.clone(),
                    WorkspaceRef {
                        dir: dir.as_path(),
                        facts: workspace,
                    },
                );
            }
            if let Some(package) = &facts.package {
                self.by_dir.insert(dir.clone(), self.facts.len());
                self.facts.push((dir.as_path(), package));
            }
        }

        let packages = (0..self.facts.len())
            .map(|index| self.link_package(index))
            .collect();
        Linked {
            packages: Packages {
                packages,
                by_dir: self.by_dir,
            },
            notes: self.notes,
        }
    }

    fn link_package(&mut self, index: usize) -> Package {
        let (dir, facts) = self.facts[index];
        let needs_workspace = matches!(facts.edition, EditionFacts::Inherited)
            || facts
                .deps
                .iter()
                .any(|dep| matches!(dep.source, DepSource::Workspace));
        let workspace = if needs_workspace {
            self.workspace_of(dir, facts)
        } else {
            None
        };

        let edition = self.edition_of(dir, facts, workspace);

        let mut tables = Tables::default();
        for dep in &facts.deps {
            let Some(resolved) = self.resolve(dir, dep, workspace) else {
                continue;
            };
            // A package does not depend on itself by name.
            if resolved.target != index {
                tables.add(dep.table, &resolved);
            }
        }

        Package {
            dir: dir.to_path_buf(),
            edition,
            build: BuildScript::of(&facts.build),
            source: self.settle(dir, tables.source),
            dev: self.settle(dir, tables.dev),
            build_deps: self.settle(dir, tables.build),
        }
    }

    /// The workspace manifest of the package in `dir`: the one `package.workspace`
    /// names, or the nearest one above it (itself included).
    ///
    /// Whether the package is a member of the workspace is not checked.
    fn workspace_of(&mut self, dir: &Path, facts: &PackageFacts) -> Option<WorkspaceRef<'m>> {
        let Some(relative) = &facts.workspace else {
            let found = dir
                .ancestors()
                .find_map(|ancestor| self.workspaces.get(ancestor).copied());
            if found.is_none() {
                self.note(LinkNote::WorkspaceRootNotSeen {
                    dir: dir.to_path_buf(),
                });
            }
            return found;
        };

        let Some(root) = normalize(&dir.join(relative)).filter(|root| self.seen.contains(root))
        else {
            self.note(LinkNote::WorkspaceRootNotSeen {
                dir: dir.to_path_buf(),
            });
            return None;
        };
        let found = self.workspaces.get(&root).copied();
        if found.is_none() {
            self.note(LinkNote::WorkspaceRootNotAManifest {
                dir: dir.to_path_buf(),
                workspace: root,
            });
        }
        found
    }

    fn edition_of(
        &mut self,
        dir: &Path,
        facts: &PackageFacts,
        workspace: Option<WorkspaceRef<'m>>,
    ) -> Edition {
        match &facts.edition {
            EditionFacts::Absent | EditionFacts::Malformed => Edition::Rust2015,
            EditionFacts::Written(written) => Edition::of(written),
            EditionFacts::Inherited => {
                // Without a workspace the note was made when it was looked for.
                let Some(workspace) = workspace else {
                    return Edition::Rust2015;
                };
                if let Some(written) = &workspace.facts.edition {
                    Edition::of(written)
                } else {
                    self.note(LinkNote::EditionNotInWorkspace {
                        dir: dir.to_path_buf(),
                    });
                    Edition::Rust2015
                }
            }
        }
    }

    /// Follows one dependency entry of the package in `dir` to the package it
    /// is and the name it has in code.
    fn resolve(
        &mut self,
        dir: &Path,
        dep: &DepFacts,
        workspace: Option<WorkspaceRef<'m>>,
    ) -> Option<Resolved> {
        let (base, path, renamed) = match &dep.source {
            DepSource::Path { path, package } => (dir, path, package.is_some()),
            DepSource::Workspace => {
                let workspace = workspace?;
                let entry = workspace
                    .facts
                    .deps
                    .iter()
                    .find(|entry| entry.key == dep.key);
                match entry.map(|entry| &entry.source) {
                    Some(DepSource::Path { path, package }) => {
                        (workspace.dir, path, package.is_some())
                    }
                    Some(_) => return None,
                    None => {
                        self.note(LinkNote::NotInWorkspaceDependencies {
                            dir: dir.to_path_buf(),
                            key: dep.key.clone(),
                        });
                        return None;
                    }
                }
            }
            DepSource::Elsewhere => return None,
        };

        let Some(target_dir) = normalize(&base.join(path)) else {
            self.note(LinkNote::PathOutsideRoot {
                dir: dir.to_path_buf(),
                key: dep.key.clone(),
            });
            return None;
        };
        let Some(&target) = self.by_dir.get(&target_dir) else {
            self.note(LinkNote::PathNotAPackage {
                dir: dir.to_path_buf(),
                key: dep.key.clone(),
                target: target_dir,
            });
            return None;
        };

        // A renamed dependency is called by its key; any other by the name
        // its package gives its library.
        let name = if renamed {
            CrateName::new(&dep.key)
        } else if let Some(name) = self.lib_name_of(target) {
            name
        } else {
            self.note(LinkNote::MissingName {
                dir: dir.to_path_buf(),
                key: dep.key.clone(),
            });
            return None;
        };
        Some(Resolved { name, target })
    }

    /// What the library of package `index` is called: `[lib] name`, or the
    /// package name.
    fn lib_name_of(&self, index: usize) -> Option<CrateName> {
        let facts = self.facts[index].1;
        facts
            .lib_name
            .as_deref()
            .or(facts.name.as_deref())
            .map(CrateName::new)
    }

    /// The table with the names that more than one package answers to dropped.
    fn settle(&mut self, dir: &Path, candidates: Candidates) -> Externs {
        let mut externs = Externs::new();
        for (name, targets) in candidates {
            let mut targets = targets.into_iter();
            match (targets.next(), targets.next()) {
                (Some(only), None) => {
                    externs.insert(name, only);
                }
                (Some(_), Some(_)) => self.note(LinkNote::AmbiguousName {
                    dir: dir.to_path_buf(),
                    name,
                }),
                (None, _) => {}
            }
        }
        externs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest;

    /// The manifests of a project: directory, and the text of its `Cargo.toml`.
    fn link(manifests: &[(&str, &str)]) -> Linked {
        let facts: Vec<(PathBuf, ManifestFacts)> = manifests
            .iter()
            .map(|(dir, text)| {
                (
                    PathBuf::from(dir),
                    manifest::parse(text).expect("test manifest should parse"),
                )
            })
            .collect();
        Packages::link(&facts)
    }

    const VIRTUAL: &str = "[workspace]\nmembers = [\"crates/*\"]\n";

    /// A manifest of edition 2021 with `body` after its `[package]` table.
    fn member(name: &str, body: &str) -> String {
        format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n{body}")
    }

    /// What `name` stands for in `target` of the package in `dir`, as the
    /// directory of the package it is, or the reason it is none.
    fn lookup(
        linked: &Linked,
        dir: &str,
        target: TargetKind,
        name: &str,
    ) -> Result<PathBuf, &'static str> {
        let package = linked
            .packages
            .package_for(&Path::new(dir).join("src/lib.rs"))
            .expect("the package is there");
        match package.extern_crate(target, name) {
            ExternLookup::Crate(found) => Ok(found.dir().to_path_buf()),
            ExternLookup::NotADependency => Err("not a dependency"),
            ExternLookup::EditionNotFollowed => Err("edition"),
        }
    }

    fn found(dir: &str) -> Result<PathBuf, &'static str> {
        Ok(PathBuf::from(dir))
    }

    fn source_of_domain(linked: &Linked, name: &str) -> Result<PathBuf, &'static str> {
        lookup(linked, "crates/domain", TargetKind::Source, name)
    }

    /// A workspace of `crates/domain`, which depends on `dependency`, and
    /// `crates/app-infra`.
    fn domain_and_infra(domain_body: &str) -> Linked {
        link(&[
            ("", VIRTUAL),
            ("crates/domain", &member("domain", domain_body)),
            ("crates/app-infra", &member("app-infra", "")),
        ])
    }

    const INFRA_DEP: &str = "\n[dependencies]\napp-infra = { path = \"../app-infra\" }\n";

    fn notes_of(linked: &Linked) -> Vec<&LinkNote> {
        linked.notes.iter().collect()
    }

    // ── names ──

    #[test]
    fn crate_name_writes_dashes_as_underscores() {
        assert_eq!(CrateName::new("app-infra").to_string(), "app_infra");
        assert_eq!(CrateName::new("app_infra").to_string(), "app_infra");
    }

    /// The library name is the name in code, and the package name is not.
    #[test]
    fn lib_name_is_the_name_in_code_and_the_package_name_is_not() {
        let linked = link(&[
            ("", VIRTUAL),
            ("crates/domain", &member("domain", INFRA_DEP)),
            (
                "crates/app-infra",
                &member("app-infra", "\n[lib]\nname = \"infra_lib\"\n"),
            ),
        ]);

        assert_eq!(
            source_of_domain(&linked, "infra_lib"),
            found("crates/app-infra")
        );
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            Err("not a dependency")
        );
    }

    #[test]
    fn a_path_is_normalized_before_it_is_looked_up() {
        let linked = link(&[
            (
                "crates/domain",
                &member(
                    "domain",
                    "\n[dependencies]\napp-infra = { path = \"./../app-infra/./\" }\n",
                ),
            ),
            ("crates/app-infra", &member("app-infra", "")),
        ]);

        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            found("crates/app-infra")
        );
        assert!(notes_of(&linked).is_empty(), "{:?}", linked.notes);
    }

    #[test]
    fn a_renamed_dependency_is_called_by_its_key() {
        let linked = domain_and_infra(
            "\n[dependencies]\ndb = { package = \"app-infra\", path = \"../app-infra\" }\n",
        );

        assert_eq!(source_of_domain(&linked, "db"), found("crates/app-infra"));
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            Err("not a dependency")
        );
    }

    #[test]
    fn workspace_true_is_taken_from_the_workspace_and_package_workspace_overrides() {
        let root = "[workspace]\nmembers = [\"crates/*\"]\n\n\
                    [workspace.dependencies]\n\
                    app-infra = { path = \"crates/app-infra\" }\n";
        let inherits = member(
            "domain",
            "\n[dependencies]\napp-infra = { workspace = true }\n",
        );
        let linked = link(&[
            ("", root),
            ("crates/domain", &inherits),
            ("crates/app-infra", &member("app-infra", "")),
        ]);
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            found("crates/app-infra")
        );

        // `package.workspace` names another root, whose entry points elsewhere.
        let other_root = "[workspace]\n\n[workspace.dependencies]\n\
                          app-infra = { path = \"../crates/other-infra\" }\n";
        let pinned = format!(
            "[package]\nname = \"domain\"\nedition = \"2021\"\nworkspace = \"../../other\"\n\
             [dependencies]\napp-infra = {{ workspace = true }}\n"
        );
        let linked = link(&[
            ("", root),
            ("other", other_root),
            ("crates/domain", &pinned),
            ("crates/app-infra", &member("app-infra", "")),
            ("crates/other-infra", &member("other-infra", "")),
        ]);
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            Err("not a dependency"),
            "the root of `package.workspace` is used, not the nearest"
        );
        assert_eq!(
            source_of_domain(&linked, "other_infra"),
            found("crates/other-infra")
        );
    }

    /// The notes of a workspace that cannot be used.
    #[test]
    fn a_workspace_that_is_missing_or_incomplete_is_noted() {
        let inherits = member(
            "domain",
            "\n[dependencies]\napp-infra = { workspace = true }\n",
        );

        // No manifest with `[workspace]` above the package.
        let linked = link(&[
            ("crates/domain", &inherits),
            ("crates/app-infra", &member("app-infra", "")),
        ]);
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            Err("not a dependency")
        );
        assert_eq!(
            linked.notes,
            [LinkNote::WorkspaceRootNotSeen {
                dir: PathBuf::from("crates/domain")
            }]
        );

        // The workspace has no such entry.
        let linked = link(&[
            ("", VIRTUAL),
            ("crates/domain", &inherits),
            ("crates/app-infra", &member("app-infra", "")),
        ]);
        assert_eq!(
            linked.notes,
            [LinkNote::NotInWorkspaceDependencies {
                dir: PathBuf::from("crates/domain"),
                key: "app-infra".to_string()
            }]
        );

        // `package.workspace` names a manifest without `[workspace]`.
        let pinned = "[package]\nname = \"domain\"\nedition = \"2021\"\nworkspace = \"..\"\n\
                      [dependencies]\napp-infra = { workspace = true }\n";
        let linked = link(&[
            ("crates", &member("crates-package", "")),
            ("crates/domain", pinned),
        ]);
        assert_eq!(
            linked.notes,
            [LinkNote::WorkspaceRootNotAManifest {
                dir: PathBuf::from("crates/domain"),
                workspace: PathBuf::from("crates")
            }]
        );
    }

    #[test]
    fn a_version_or_a_git_dependency_is_not_linked() {
        let linked = domain_and_infra(
            "\n[dependencies]\nserde = \"1\"\napp-infra = \"0.1\"\n\
             other = { git = \"https://example.com/other\" }\n",
        );

        assert_eq!(source_of_domain(&linked, "serde"), Err("not a dependency"));
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            Err("not a dependency")
        );
        assert_eq!(source_of_domain(&linked, "other"), Err("not a dependency"));
        assert!(notes_of(&linked).is_empty(), "{:?}", linked.notes);
    }

    /// A path that is not a package, or that leaves the root, is noted.
    #[test]
    fn a_path_that_is_no_package_or_leaves_the_root_is_noted() {
        let linked = domain_and_infra(
            "\n[dependencies]\nnowhere = { path = \"../nowhere\" }\n\
             outside = { path = \"../../../outside\" }\n",
        );

        assert!(linked.notes.contains(&LinkNote::PathNotAPackage {
            dir: PathBuf::from("crates/domain"),
            key: "nowhere".to_string(),
            target: PathBuf::from("crates/nowhere")
        }));
        assert!(linked.notes.contains(&LinkNote::PathOutsideRoot {
            dir: PathBuf::from("crates/domain"),
            key: "outside".to_string()
        }));
    }

    // ── what a target sees ──

    #[test]
    fn a_target_cfg_dependency_is_in_the_table_it_names() {
        let linked = domain_and_infra(
            "\n[target.'cfg(windows)'.dependencies]\napp-infra = { path = \"../app-infra\" }\n",
        );

        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            found("crates/app-infra")
        );
    }

    /// A dev dependency is seen by `tests/` and not by `src/`; a build
    /// dependency only by the build script.
    #[test]
    fn each_target_sees_its_own_tables() {
        let linked = link(&[
            ("", VIRTUAL),
            (
                "crates/domain",
                &member(
                    "domain",
                    "\n[dependencies]\nnormal = { path = \"../normal\" }\n\n\
                     [dev-dependencies]\ndev = { path = \"../dev\" }\n\n\
                     [build-dependencies]\ncodegen = { path = \"../codegen\" }\n",
                ),
            ),
            ("crates/normal", &member("normal", "")),
            ("crates/dev", &member("dev", "")),
            ("crates/codegen", &member("codegen", "")),
        ]);
        let sees = |target, name: &str| lookup(&linked, "crates/domain", target, name).is_ok();

        assert!(sees(TargetKind::Source, "normal"));
        assert!(!sees(TargetKind::Source, "dev"));
        assert!(!sees(TargetKind::Source, "codegen"));

        assert!(sees(TargetKind::Dev, "normal"));
        assert!(sees(TargetKind::Dev, "dev"));
        assert!(!sees(TargetKind::Dev, "codegen"));

        assert!(!sees(TargetKind::Build, "normal"));
        assert!(!sees(TargetKind::Build, "dev"));
        assert!(sees(TargetKind::Build, "codegen"));

        assert!(!sees(TargetKind::Other, "normal"));
    }

    #[test]
    fn target_of_tells_the_targets_apart() {
        let linked = domain_and_infra("");
        let package = linked
            .packages
            .package_for(Path::new("crates/domain/src/lib.rs"))
            .expect("package");
        let target = |path: &str| package.target_of(Path::new(path));

        assert_eq!(target("crates/domain/src/lib.rs"), TargetKind::Source);
        assert_eq!(target("crates/domain/src/bin/x.rs"), TargetKind::Source);
        assert_eq!(target("crates/domain/tests/it.rs"), TargetKind::Dev);
        assert_eq!(target("crates/domain/examples/e.rs"), TargetKind::Dev);
        assert_eq!(target("crates/domain/benches/b.rs"), TargetKind::Dev);
        assert_eq!(target("crates/domain/build.rs"), TargetKind::Build);
        assert_eq!(target("crates/domain/gen.rs"), TargetKind::Other);
    }

    /// The build script is where `package.build` says.
    #[test]
    fn target_of_follows_package_build() {
        let linked = link(&[(
            "crates/domain",
            &member("domain", "build = \"gen/build.rs\"\n"),
        )]);
        let package = linked
            .packages
            .package_for(Path::new("crates/domain/src/lib.rs"))
            .expect("package");

        assert_eq!(
            package.target_of(Path::new("crates/domain/gen/build.rs")),
            TargetKind::Build
        );
        assert_eq!(
            package.target_of(Path::new("crates/domain/build.rs")),
            TargetKind::Other
        );
    }

    /// A build script under `src/` is the build script, not a file of `src/`:
    /// it sees `[build-dependencies]` and not `[dependencies]`.
    #[test]
    fn build_script_under_src_is_the_build_target() {
        let linked = link(&[
            ("", VIRTUAL),
            (
                "crates/domain",
                &member(
                    "domain",
                    "build = \"src/build.rs\"\n\n\
                     [dependencies]\nnormal = { path = \"../normal\" }\n\n\
                     [build-dependencies]\ncodegen = { path = \"../codegen\" }\n",
                ),
            ),
            ("crates/normal", &member("normal", "")),
            ("crates/codegen", &member("codegen", "")),
        ]);
        let package = linked
            .packages
            .package_for(Path::new("crates/domain/src/lib.rs"))
            .expect("package");

        let script = package.target_of(Path::new("crates/domain/src/build.rs"));
        assert_eq!(script, TargetKind::Build);
        assert_eq!(
            package.target_of(Path::new("crates/domain/src/lib.rs")),
            TargetKind::Source
        );
        assert!(matches!(
            package.extern_crate(script, "codegen"),
            ExternLookup::Crate(_)
        ));
        assert_eq!(
            package.extern_crate(script, "normal"),
            ExternLookup::NotADependency
        );
    }

    /// `build = false`, `build = true` and a build script that is not a boolean
    /// or a string.
    #[test]
    fn build_false_has_no_script_and_true_is_the_default() {
        let target_of_build_rs = |build: &str| {
            let linked = link(&[(
                "crates/domain",
                &member("domain", &format!("build = {build}\n")),
            )]);
            linked
                .packages
                .package_for(Path::new("crates/domain/src/lib.rs"))
                .expect("package")
                .target_of(Path::new("crates/domain/build.rs"))
        };

        assert_eq!(target_of_build_rs("false"), TargetKind::Other);
        assert_eq!(target_of_build_rs("true"), TargetKind::Build);
        // Not a boolean or a string: read as the default, and said.
        assert_eq!(target_of_build_rs("1"), TargetKind::Build);
    }

    // ── what is ambiguous, and what is not ──

    #[test]
    fn a_name_two_packages_answer_to_is_dropped_and_noted() {
        let linked = link(&[
            ("", VIRTUAL),
            (
                "crates/domain",
                &member(
                    "domain",
                    "\n[dependencies]\nfirst = { package = \"one\", path = \"../one\" }\n\
                     \n[dev-dependencies]\nfirst = { package = \"two\", path = \"../two\" }\n",
                ),
            ),
            ("crates/one", &member("one", "")),
            ("crates/two", &member("two", "")),
        ]);

        // The same key in two tables is the same name for the dev target only.
        assert_eq!(source_of_domain(&linked, "first"), found("crates/one"));
        assert_eq!(
            lookup(&linked, "crates/domain", TargetKind::Dev, "first"),
            Err("not a dependency")
        );
        assert_eq!(
            linked.notes,
            [LinkNote::AmbiguousName {
                dir: PathBuf::from("crates/domain"),
                name: CrateName::new("first")
            }]
        );
    }

    #[test]
    fn edition_decides_whether_a_name_is_followed() {
        let linked_with = |edition: &str| {
            link(&[
                ("", VIRTUAL),
                (
                    "crates/domain",
                    &format!("[package]\nname = \"domain\"\n{edition}{INFRA_DEP}"),
                ),
                ("crates/app-infra", &member("app-infra", "")),
            ])
        };

        for (written, expected) in [
            ("", Err("edition")),
            ("edition = \"2015\"\n", Err("edition")),
            ("edition = 2021\n", Err("edition")),
            ("edition = \"2018\"\n", found("crates/app-infra")),
            ("edition = \"2021\"\n", found("crates/app-infra")),
        ] {
            let linked = linked_with(written);
            assert_eq!(
                source_of_domain(&linked, "app_infra"),
                expected,
                "{written:?}"
            );
        }
    }

    /// An inherited edition is the workspace's.
    #[test]
    fn an_inherited_edition_is_the_workspaces() {
        let inherits =
            format!("[package]\nname = \"domain\"\nedition.workspace = true\n{INFRA_DEP}");
        let with_root = |root: &str| {
            link(&[
                ("", root),
                ("crates/domain", &inherits),
                ("crates/app-infra", &member("app-infra", "")),
            ])
        };

        let linked = with_root(&format!(
            "{VIRTUAL}\n[workspace.package]\nedition = \"2021\"\n"
        ));
        assert_eq!(
            source_of_domain(&linked, "app_infra"),
            found("crates/app-infra")
        );

        let linked = with_root(VIRTUAL);
        assert_eq!(source_of_domain(&linked, "app_infra"), Err("edition"));
        assert_eq!(
            linked.notes,
            [LinkNote::EditionNotInWorkspace {
                dir: PathBuf::from("crates/domain")
            }]
        );
    }

    #[test]
    fn a_package_does_not_find_itself_by_name() {
        let linked = link(&[
            ("", VIRTUAL),
            (
                "crates/app-infra",
                &member(
                    "app-infra",
                    "\n[dependencies]\napp-infra = { path = \".\" }\n",
                ),
            ),
        ]);

        assert_eq!(
            lookup(&linked, "crates/app-infra", TargetKind::Source, "app_infra"),
            Err("not a dependency")
        );
    }

    // ── notes ──

    #[test]
    fn every_note_has_a_level() {
        let dir = PathBuf::from("crates/a");
        let key = "k".to_string();
        let cases = [
            (
                LinkNote::PathOutsideRoot {
                    dir: dir.clone(),
                    key: key.clone(),
                },
                NoteLevel::Debug,
            ),
            (
                LinkNote::WorkspaceRootNotSeen { dir: dir.clone() },
                NoteLevel::Debug,
            ),
            (
                LinkNote::WorkspaceRootNotAManifest {
                    dir: dir.clone(),
                    workspace: PathBuf::from("w"),
                },
                NoteLevel::Warn,
            ),
            (
                LinkNote::NotInWorkspaceDependencies {
                    dir: dir.clone(),
                    key: key.clone(),
                },
                NoteLevel::Warn,
            ),
            (
                LinkNote::EditionNotInWorkspace { dir: dir.clone() },
                NoteLevel::Warn,
            ),
            (
                LinkNote::PathNotAPackage {
                    dir: dir.clone(),
                    key: key.clone(),
                    target: PathBuf::from("t"),
                },
                NoteLevel::Warn,
            ),
            (
                LinkNote::AmbiguousName {
                    dir: dir.clone(),
                    name: CrateName::new("n"),
                },
                NoteLevel::Warn,
            ),
            (
                LinkNote::MissingName {
                    dir: dir.clone(),
                    key,
                },
                NoteLevel::Warn,
            ),
            (
                LinkNote::Manifest {
                    dir,
                    issue: ManifestIssue::MalformedField { field: "f" },
                },
                NoteLevel::Warn,
            ),
        ];

        for (note, level) in cases {
            assert_eq!(note.level(), level, "{note}");
        }
    }

    #[test]
    fn a_name_that_is_not_there_is_noted_and_a_malformed_field_is_passed_on() {
        let linked = link(&[
            (
                "crates/domain",
                &member(
                    "domain",
                    "\n[dependencies]\nnameless = { path = \"../nameless\" }\n",
                ),
            ),
            (
                "crates/nameless",
                "[package]\nversion = \"0.1.0\"\nedition = 2021\n",
            ),
        ]);

        assert!(linked.notes.contains(&LinkNote::MissingName {
            dir: PathBuf::from("crates/domain"),
            key: "nameless".to_string()
        }));
        assert!(linked.notes.contains(&LinkNote::Manifest {
            dir: PathBuf::from("crates/nameless"),
            issue: ManifestIssue::MalformedField {
                field: "package.edition"
            }
        }));
    }

    // ── which package a file belongs to (was `CrateRoots`) ──

    fn root_packages(dirs: &[&str]) -> Packages {
        let manifests: Vec<(&str, String)> =
            dirs.iter().map(|dir| (*dir, member("p", ""))).collect();
        let borrowed: Vec<(&str, &str)> = manifests
            .iter()
            .map(|(dir, text)| (*dir, text.as_str()))
            .collect();
        link(&borrowed).packages
    }

    fn dir_of(packages: &Packages, file: &str) -> Option<PathBuf> {
        packages
            .package_for(Path::new(file))
            .map(|package| package.dir().to_path_buf())
    }

    #[test]
    fn longest_matching_package_wins() {
        let packages = root_packages(&["", "crates/x", "crates/x/inner"]);

        assert_eq!(
            dir_of(&packages, "crates/x/inner/src/a.rs"),
            Some(PathBuf::from("crates/x/inner"))
        );
        assert_eq!(
            dir_of(&packages, "crates/x/src/a.rs"),
            Some(PathBuf::from("crates/x"))
        );
        assert_eq!(dir_of(&packages, "src/a.rs"), Some(PathBuf::new()));
    }

    #[test]
    fn match_is_by_component_not_by_prefix() {
        let packages = root_packages(&["crates/x"]);

        assert_eq!(dir_of(&packages, "crates/x-core/src/a.rs"), None);
    }

    #[test]
    fn no_match_is_no_package() {
        assert_eq!(dir_of(&root_packages(&["crates/a"]), "src/a.rs"), None);
        assert_eq!(dir_of(&Packages::default(), "src/a.rs"), None);
    }

    /// A virtual manifest is not a package.
    #[test]
    fn a_virtual_manifest_is_not_a_package() {
        let packages = link(&[("", VIRTUAL)]).packages;

        assert_eq!(dir_of(&packages, "src/a.rs"), None);
    }
}
