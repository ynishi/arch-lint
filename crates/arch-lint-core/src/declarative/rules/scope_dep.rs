//! `[[deny-scope-dep]]` (ALD003): denies scope-crossing dependencies, plus the
//! [`ScopeDepVisitor`] shared with the layering rule.

use std::sync::Arc;

use syn::spanned::Spanned;

use crate::context::FileContext;
use crate::declarative::model::{DeclarativeConfig, ScopeDep, ScopeName};
use crate::packages::{ExternLookup, PathOrigin, SourceAnchor};
use crate::rule::Rule;
use crate::types::{Location, Violation};

use super::allow_scope::ItemScope;
use super::binding_walk::{walk_file, PathSink, WalkCtx};
use super::suppress::ScopeMark;
use super::use_bindings::{Head, HiddenBy, Resolution, TargetPath};
use super::{
    expand_use_tree, inline_path_to_string, is_relative_path, Decision, ResolvedUse, Suppressions,
};

const SCOPE_DEP_NAME: &str = "deny-scope-dep";
const SCOPE_DEP_CODE: &str = "ALD003";

/// A per-file rule that enforces `[[deny-scope-dep]]` declarations.
///
/// Detects `use crate::...` imports and inline qualified paths
/// (e.g. `crate::infra::db::connect()`) that cross denied scope boundaries.
/// For example, if `domain` must not depend on `infra`, then files in
/// `src/domain/**` must not reference `crate::infra::...`.
///
/// Scope globs are relative to the analyzer root. `crate::`, `self::` and
/// `super::` paths are resolved against the package the referencing file
/// belongs to ([`FileContext::crate_root`]), so one config at a workspace root
/// covers its member crates (`crates/core/src/domain/**`).
///
/// A path that starts with the name another package under the root has for the
/// referencing package (`use app_infra::db::Pool;`, `app_infra::db::connect()`)
/// is resolved against that package's library (its `src/`, or the directory of
/// its `[lib] path`), when nothing in the file can be that name (see
/// `UseBindings` and `docs/declarative-rules.md`).
///
/// Inline path checking can be disabled per rule with `check-inline = false`.
///
/// An inline path is resolved as written, and, when that reaches no scope,
/// through the name its first segment is bound to by the file's `use`
/// declarations: with `use crate::infra;` in scope, `infra::db::connect()` is
/// the path `crate::infra::db::connect` (see `UseBindings` for what is
/// resolved). The report shows both,
/// `` `infra::db::connect` (resolves to `crate::infra::db::connect`) ``. The
/// resolved path is considered only when the `use` line did not reach a scope
/// that the same rule denies: the `use` line has already decided that
/// dependency, so it is reported there once, and an allow on the `use` line is
/// not undone where the name is used. This matters when a scope is narrower
/// than the module that is imported (scope `src/infra/db/**` and
/// `use crate::infra;`), where the `use` line reaches no scope at all.
///
/// # Limitations (v1)
///
/// - Resolves `crate::`, `self::` and `super::` paths, and paths that start
///   with the name of another package under the root; bare paths of the
///   referencing package's own modules (`use infra::db;`, edition-2015 style),
///   packages outside the root, version or git dependencies and `pub use`
///   re-export chasing are not followed
/// - Names a `use` binds are followed for inline paths only as far as
///   `UseBindings` goes: glob imports other than `use super::*;` at the top of
///   a module, re-exports, type aliases, qualified self types and the inside of
///   macros are not (a glob of the crate's own modules, or an item macro, makes
///   the names it could bring unseen, so a path that starts with one of them is
///   not taken to be another package). Only the type namespace is
///   tracked, and for a name imported twice the first import wins, so with
///   `use crate::app::db;` (a function) before `use crate::infra::db;` (a
///   module), `db::pool::connect()` resolves to `crate::app::db::pool::connect`
///   and a reference into an infra scope is missed
/// - `use a::{self};` is still the path `a::self` as a `use` line, so a scope
///   whose glob names the module file exactly (`src/infra/mod.rs`) is not
///   reached by that line; `a::...` inline paths through the name it binds
///   are reached
/// - Maps modules to files by the standard layout, in the directory of the
///   library's crate root file (`<package>/src/` unless `[lib] path` says
///   otherwise); the `path` of `[[bin]]`, `[[test]]`, `[[example]]` and
///   `[[bench]]` and `#[path = ".."]` attributes are ignored. A `[lib] path`
///   that leaves the package is not followed: its `crate::` paths reach no scope
/// - `self::` / `super::` are resolved only for files that are modules of the
///   library, which are the files under the directory of its crate root file
///   (`src/` by default), excluding `src/bin/` and the build script (each file
///   under `src/bin/`, like `tests/` and `benches/`, is its own crate root, so
///   there is no single module path to resolve against). A binary file
///   resolves `crate::` against the library like any other: `crate::` paths
///   are unaffected by this. When the library is not in `src/`, the files under
///   `src/` (`src/main.rs` included) are files of binaries and have no module
///   path
pub struct ScopeDepRule {
    config: Arc<DeclarativeConfig>,
}

impl ScopeDepRule {
    /// Creates a new scope-dep rule backed by the given config.
    #[must_use]
    pub fn new(config: Arc<DeclarativeConfig>) -> Self {
        Self { config }
    }
}

impl Rule for ScopeDepRule {
    fn name(&self) -> &'static str {
        SCOPE_DEP_NAME
    }

    fn code(&self) -> &'static str {
        SCOPE_DEP_CODE
    }

    fn description(&self) -> &'static str {
        "Deny scope-level dependencies"
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        // Determine which scopes this file belongs to
        let file_scopes = self.config.scopes_for_path(&ctx.relative_path);
        if file_scopes.is_empty() {
            return vec![];
        }

        // Find applicable deny-scope-dep rules where this file's scope is the "from"
        let applicable: Vec<&ScopeDep> = self
            .config
            .scope_deps()
            .iter()
            .filter(|dep| file_scopes.contains(&dep.from_scope()))
            .collect();

        if applicable.is_empty() {
            return vec![];
        }

        let scopes = Suppressions::new(
            SCOPE_DEP_NAME,
            SCOPE_DEP_CODE,
            applicable.iter().map(|d| (d.display_name(), d.severity())),
        );

        let visitor = ScopeDepVisitor::new(ctx, &self.config, applicable, SCOPE_DEP_CODE, scopes);
        visitor.run(ast)
    }
}

/// Shared visitor for scope-crossing dependencies.
///
/// Used by both [`ScopeDepRule`] (`ALD003`) and
/// [`LayeringRule`](super::LayeringRule) (`ALD004`); `code` selects which code
/// the violations are reported under.
pub(super) struct ScopeDepVisitor<'a> {
    pub(super) ctx: &'a FileContext<'a>,
    /// Where the paths of the file start from (`ctx.path_origin()`, made once).
    origin: PathOrigin<'a>,
    pub(super) config: &'a DeclarativeConfig,
    pub(super) applicable: Vec<&'a ScopeDep>,
    pub(super) code: &'static str,
    /// Suppression state, one entry per rule in `applicable` and in the same
    /// order.
    pub(super) scopes: Suppressions,
    pub(super) violations: Vec<Violation>,
    /// One entry per item the walk is inside: the suppression scope it opened.
    marks: Vec<ScopeMark>,
}

impl<'a> ScopeDepVisitor<'a> {
    /// Creates a visitor ready to run over one file's AST.
    pub(super) fn new(
        ctx: &'a FileContext<'a>,
        config: &'a DeclarativeConfig,
        applicable: Vec<&'a ScopeDep>,
        code: &'static str,
        scopes: Suppressions,
    ) -> Self {
        Self {
            ctx,
            origin: ctx.path_origin(),
            config,
            applicable,
            code,
            scopes,
            violations: Vec::new(),
            marks: Vec::new(),
        }
    }

    /// Walks `ast` and returns the violations collected.
    pub(super) fn run(mut self, ast: &syn::File) -> Vec<Violation> {
        let ctx = self.ctx;
        walk_file(ast, ctx.crate_module(), &mut self);
        self.violations
    }
}

/// Converts a `crate::x::y::z` module path to candidate file paths
/// and returns the scopes that any candidate belongs to.
///
/// `source` is where the `crate::` paths of the referencing file's library are
/// looked up: the root-relative source directory of the package the file
/// belongs to (`src/` of it by default, the directory of the crate root file
/// when `[lib] path` is written). Tries both `<source dir>/x/y/z.rs` and
/// `<source dir>/x/y/z/mod.rs` to handle the two standard Rust module layout
/// conventions; scope globs are matched against these root-relative
/// candidates. A `source` with no directory (the library is outside the
/// package, so none of its modules can be seen) resolves to no scope.
///
/// Only handles `crate::` prefixed paths; external crates return an empty
/// vec. `self::` and `super::` paths are rewritten to a `crate::` path by
/// [`resolve_relative_target_scopes`] before reaching here — calling this
/// function directly with a `self::` / `super::` path also returns an empty
/// vec, since it does not have the current module to rewrite against. So does
/// a path that starts with the name of another package: it is the caller's
/// ([`resolve_relative_target_scopes`]) to turn it into a `crate::` path of
/// that package, with the package's own source directory.
pub(super) fn resolve_target_scopes<'a>(
    config: &'a DeclarativeConfig,
    source: impl Into<SourceAnchor>,
    use_path: &str,
) -> Vec<&'a crate::declarative::model::ScopeName> {
    let Some(rest) = use_path.strip_prefix("crate::") else {
        return vec![];
    };

    let segments: Vec<&str> = rest.split("::").collect();
    let Some((last, parents)) = segments.split_last() else {
        return vec![];
    };

    let source = source.into();
    let Some(source_dir) = source.source_dir() else {
        return vec![];
    };
    let mut module_dir = source_dir.path().to_path_buf();
    module_dir.extend(parents);

    // Try both module layout conventions:
    //   1. <source dir>/x/y/z.rs        (file-per-module)
    //   2. <source dir>/x/y/z/mod.rs    (directory-with-mod)
    let candidates = [
        module_dir.join(format!("{last}.rs")),
        module_dir.join(last).join("mod.rs"),
    ];

    for candidate in &candidates {
        let scopes = config.scopes_for_path(candidate);
        if !scopes.is_empty() {
            return scopes;
        }
    }

    vec![]
}

/// Rewrites a `self::` or `super::` path relative to `current_module` into
/// the equivalent `crate::`-prefixed path. `current_module` is the module
/// path of the file (or inline `mod` block) containing the reference, in
/// the shape [`FileContext::crate_module`] returns.
///
/// Returns `None` when a `super::` climbs above the crate root. Paths that
/// are not `self::` / `super::` prefixed are returned unchanged (so this is
/// safe to call unconditionally).
fn rewrite_relative_path(path: &str, current_module: &[String]) -> Option<String> {
    let mut tokens = path.split("::");
    let Some(head) = tokens.next() else {
        return Some(path.to_string());
    };

    match head {
        "self" => {
            let mut segments = current_module.to_vec();
            segments.extend(tokens.map(str::to_string));
            Some(format!("crate::{}", segments.join("::")))
        }
        "super" => {
            let mut segments = current_module.to_vec();
            segments.pop()?;
            let mut rest = tokens;
            loop {
                match rest.next() {
                    Some("super") => {
                        segments.pop()?;
                    }
                    Some(other) => {
                        segments.push(other.to_string());
                        break;
                    }
                    None => break,
                }
            }
            segments.extend(rest.map(str::to_string));
            Some(format!("crate::{}", segments.join("::")))
        }
        _ => Some(path.to_string()),
    }
}

/// Resolves a `use`/inline path to scopes: the one entry for it. What the first
/// segment of the path names is not decided here: it is the [`Head`] the path
/// carries ([`TargetPath::head`]).
///
/// - `Anchored`: a path of the package `origin` is in. `crate::`, `self::` and
///   `super::` paths are followed relative to `current_module`, inside the
///   library of that package: its source directory, `src/` unless `[lib] path`
///   says otherwise. `self::` and `super::` are rewritten to the equivalent
///   `crate::` path
///   (see [`rewrite_relative_path`]) and resolved exactly as a `crate::` path
///   would be (see [`resolve_target_scopes`]); a `super::` that climbs above
///   the crate root, or a `self::` / `super::` path with no `current_module`
///   (the file itself has none, see [`FileContext::crate_module`]), resolves
///   to no scope.
/// - `Extern`: the name of a package that the target of the file depends on
///   (`origin.extern_crate(..)`) is followed as a `crate::` path of that
///   package. Any other name (`std`, a version dependency, a package outside
///   the root) reaches no scope.
/// - `Bound`: a name of the file itself, which is never followed: following it
///   would require resolving `pub use` re-export chains, which is out of scope
///   (see [`ScopeDepRule`] limitations).
/// - `Unseen`: a name that something the walk cannot see might answer. It
///   reaches no scope; when it is the name of a package it would otherwise
///   have followed, that is logged at debug level.
///
/// `current_module` is read only when `path` is relative
/// (`is_relative_path(path)`); callers pass the module the walk is in
/// ([`WalkCtx::module`]), which the walk keeps up to date at no extra cost.
pub(super) fn resolve_relative_target_scopes<'a, 'p>(
    config: &'a DeclarativeConfig,
    origin: impl Into<PathOrigin<'p>>,
    current_module: Option<&[String]>,
    path: impl Into<TargetPath>,
) -> Vec<&'a crate::declarative::model::ScopeName> {
    let origin = origin.into();
    let path = path.into();
    match path.head() {
        Head::Anchored => anchored_scopes(config, origin, current_module, path.path()),
        Head::Extern => extern_scopes(config, origin, path.path()),
        Head::Bound => vec![],
        Head::Unseen(by) => {
            log_unseen(origin, path.path(), by);
            vec![]
        }
    }
}

/// The scopes of a `crate::`, `self::` or `super::` path.
fn anchored_scopes<'a>(
    config: &'a DeclarativeConfig,
    origin: PathOrigin<'_>,
    current_module: Option<&[String]>,
    path: &str,
) -> Vec<&'a crate::declarative::model::ScopeName> {
    if path.starts_with("crate::") {
        return resolve_target_scopes(config, origin.source_dir(), path);
    }
    if is_relative_path(path) {
        let Some(current_module) = current_module else {
            return vec![];
        };
        return match rewrite_relative_path(path, current_module) {
            Some(rewritten) => resolve_target_scopes(config, origin.source_dir(), &rewritten),
            None => vec![],
        };
    }
    vec![]
}

/// The scopes of a path that starts with the name of an extern crate: when the
/// name is that of a package the target depends on, the rest of the path is a
/// `crate::` path of that package.
fn extern_scopes<'a>(
    config: &'a DeclarativeConfig,
    origin: PathOrigin<'_>,
    path: &str,
) -> Vec<&'a crate::declarative::model::ScopeName> {
    let Some((name, rest)) = path.split_once("::") else {
        return vec![];
    };
    match origin.extern_crate(name) {
        ExternLookup::Crate(package) => {
            resolve_target_scopes(config, package.source_dir(), &format!("crate::{rest}"))
        }
        ExternLookup::NotADependency | ExternLookup::EditionNotFollowed => vec![],
    }
}

/// Says, at debug level, that a path was not followed although it starts with
/// the name of a package: something that `by` names could bind it.
fn log_unseen(origin: PathOrigin<'_>, path: &str, by: HiddenBy) {
    let Some((name, _)) = path.split_once("::") else {
        return;
    };
    if matches!(origin.extern_crate(name), ExternLookup::Crate(_)) {
        tracing::debug!(
            reference = path,
            "not followed: `{name}` is the name of a package, but {by} could bind it"
        );
    }
}

/// What the first segment of the path of a `use` line names, decided in the
/// frame the `use` item is in (the one the walk calls its callback in).
///
/// `ScopeDepVisitor` and the scope graph collector both read the line through
/// it.
pub(super) fn use_target(
    node: &syn::ItemUse,
    use_item: &ResolvedUse,
    at: &WalkCtx<'_>,
) -> TargetPath {
    at.bindings()
        .use_line(node.leading_colon.is_some(), &use_item.path)
}

/// How an inline path reached the scopes of an [`InlineTarget`].
pub(super) enum InlineVia<'a> {
    /// The path as written reached a scope.
    Written,
    /// The path as written reached none, and its first segment is bound by an
    /// import: a `use` leaf, the `Self` of an `impl`, or an `extern crate`.
    Import {
        /// The path through the binding (`crate::infra::db::connect` for
        /// `infra::db::connect` with `use crate::infra;`), with a leading
        /// `self::` / `super::` rewritten to the `crate::` path it was
        /// matched as.
        full: String,
        /// The scopes the import itself reached: the `use` leaf, or for `Self`
        /// the self type of the `impl`. Empty when no line checked it
        /// (`extern crate`) or when it reached no scope.
        import_reached: Vec<&'a ScopeName>,
    },
}

/// The scopes an inline path reaches, and how.
///
/// Built only by [`resolve_inline_target`], the one place that decides what an
/// inline path refers to; [`InlineTarget::undecided`] is the one place that
/// decides whether the import already settled the dependency.
pub(super) struct InlineTarget<'a> {
    scopes: Vec<&'a ScopeName>,
    via: InlineVia<'a>,
    /// The path as written.
    written: String,
}

impl<'a> InlineTarget<'a> {
    /// The path as written, which is what a report and a graph site show.
    pub(super) fn written(&self) -> &str {
        &self.written
    }

    /// How the scopes were reached.
    pub(super) fn via(&self) -> &InlineVia<'a> {
        &self.via
    }

    /// The scopes this reference reaches that the import has not already
    /// settled.
    ///
    /// `concerns` says, for the caller, whether the import has done something
    /// about a scope: a rule that denies the scope has reported or suppressed
    /// it on the import, the graph has recorded a site for it. When the import
    /// reached any scope the caller is concerned with, the import decided and
    /// nothing is left: reporting the same dependency again where the name is
    /// used would double it, or break an allow that sits on the import. A path
    /// that reached a scope as written has no import to defer to and keeps all
    /// of them.
    pub(super) fn undecided(&self, concerns: impl Fn(&ScopeName) -> bool) -> &[&'a ScopeName] {
        if let InlineVia::Import { import_reached, .. } = &self.via {
            if import_reached.iter().any(|&scope| concerns(scope)) {
                return &[];
            }
        }
        &self.scopes
    }
}

/// Resolves what an inline path refers to, in terms of scopes.
///
/// `UseBindings::resolve` says what the path stands for, and with it what its
/// first segment names: a path that means what is written is resolved as it
/// is, and one whose first segment an import at the position of `at` binds is
/// resolved through that binding (`self::` / `super::` in it are rewritten
/// against `at.module()`: a binding that a parent module made is already lifted
/// to the module of `at`). `None` when the path is not a qualified path, reaches
/// no scope, or starts with an item of the file itself.
pub(super) fn resolve_inline_target<'a>(
    config: &'a DeclarativeConfig,
    origin: PathOrigin<'_>,
    node: &syn::Path,
    at: &WalkCtx<'_>,
) -> Option<InlineTarget<'a>> {
    let written = inline_path_to_string(node)?;

    match at.bindings().resolve(node) {
        Resolution::Written(path) => {
            let scopes = resolve_relative_target_scopes(config, origin, at.module(), path);
            if scopes.is_empty() {
                return None;
            }
            Some(InlineTarget {
                scopes,
                via: InlineVia::Written,
                written,
            })
        }
        Resolution::Imported { decided, full } => {
            let scopes = resolve_relative_target_scopes(config, origin, at.module(), full.clone());
            if scopes.is_empty() {
                return None;
            }
            let import_reached: Vec<&ScopeName> = decided
                .iter()
                .flat_map(|line| {
                    resolve_relative_target_scopes(config, origin, at.module(), line.target_here())
                })
                .collect();
            // Carry the path that was actually matched: a `self::` / `super::`
            // target says nothing to the reader of a report until it is
            // anchored at the crate root.
            let full = match at.module() {
                Some(module) if is_relative_path(full.path()) => {
                    rewrite_relative_path(full.path(), module)
                        .unwrap_or_else(|| full.path().to_string())
                }
                _ => full.path().to_string(),
            };
            Some(InlineTarget {
                scopes,
                via: InlineVia::Import {
                    full,
                    import_reached,
                },
                written,
            })
        }
        Resolution::Local => None,
    }
}

/// How an inline path is shown in a report: as written, plus the path through
/// the import when that is what reached the scope (and differs from what is
/// written, as it does not for `use app_infra;` and `app_infra::db::connect()`).
fn shown(target: &InlineTarget<'_>) -> String {
    match target.via() {
        InlineVia::Import { full, .. } if full != target.written() => {
            format!("`{}` (resolves to `{full}`)", target.written())
        }
        InlineVia::Written | InlineVia::Import { .. } => format!("`{}`", target.written()),
    }
}

impl PathSink for ScopeDepVisitor<'_> {
    fn enter_item(&mut self, item: &ItemScope<'_>) {
        let mark = self.scopes.enter(item);
        self.marks.push(mark);
    }

    fn exit_item(&mut self, _item: &ItemScope<'_>) {
        if let Some(mark) = self.marks.pop() {
            self.scopes.exit(mark);
        }
    }

    fn use_item(&mut self, node: &syn::ItemUse, at: &WalkCtx<'_>) {
        let resolved = expand_use_tree(&node.tree, "");

        for use_item in &resolved {
            let target_scopes = resolve_relative_target_scopes(
                self.config,
                self.origin,
                at.module(),
                use_target(node, use_item, at),
            );

            for (index, dep) in self.applicable.iter().enumerate() {
                for target_scope in &target_scopes {
                    if !dep.is_denied(target_scope) {
                        continue;
                    }
                    match self.scopes.decide(
                        index,
                        self.ctx,
                        self.code,
                        use_item.span,
                        Some(&node.attrs),
                    ) {
                        Decision::Suppressed => {}
                        Decision::MissingReason(warning) => self.violations.push(*warning),
                        Decision::Report => {
                            let start = use_item.span.start();
                            let location = Location::new(
                                self.ctx.relative_path.clone(),
                                start.line,
                                start.column + 1,
                            );

                            let mut violation = Violation::new(
                                self.code,
                                dep.display_name(),
                                dep.severity(),
                                location,
                                format!(
                                    "{}: `{}` (scope `{}` \u{2192} scope `{}`)",
                                    dep.message(),
                                    use_item.path,
                                    dep.from_scope(),
                                    target_scope,
                                ),
                            );
                            if let Some(doc) = dep.doc_ref() {
                                violation = violation.with_doc_ref(doc);
                            }

                            self.violations.push(violation);
                        }
                    }
                }
            }
        }
    }

    fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>) {
        // `use` statements contain `UseTree` nodes, not `syn::Path`,
        // so this never double-reports an import already flagged above.
        let Some(target) = resolve_inline_target(self.config, self.origin, node, at) else {
            return;
        };

        for (index, dep) in self.applicable.iter().enumerate() {
            if !dep.check_inline() {
                continue;
            }
            // Per rule: the `use` line has decided a dependency only for a
            // rule that denies the scope it reached.
            for target_scope in target.undecided(|scope| dep.is_denied(scope)) {
                if !dep.is_denied(target_scope) {
                    continue;
                }
                match self
                    .scopes
                    .decide(index, self.ctx, self.code, node.span(), None)
                {
                    Decision::Suppressed => {}
                    Decision::MissingReason(warning) => self.violations.push(*warning),
                    Decision::Report => {
                        let start = node.span().start();
                        let location = Location::new(
                            self.ctx.relative_path.clone(),
                            start.line,
                            start.column + 1,
                        );

                        let mut violation = Violation::new(
                            self.code,
                            dep.display_name(),
                            dep.severity(),
                            location,
                            format!(
                                "{}: {} (scope `{}` \u{2192} scope `{}`)",
                                dep.message(),
                                shown(&target),
                                dep.from_scope(),
                                target_scope,
                            ),
                        );
                        if let Some(doc) = dep.doc_ref() {
                            violation = violation.with_doc_ref(doc);
                        }

                        self.violations.push(violation);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        app_packages, link_packages, make_ctx, make_ctx_in, package_manifest, parse_file,
        INFRA_DEPENDENCY, VIRTUAL_ROOT,
    };
    use super::*;
    use crate::declarative::model::*;
    use crate::packages::Packages;
    use crate::types::Severity;
    use std::path::Path;

    fn make_scope_dep_config() -> Arc<DeclarativeConfig> {
        let scopes = vec![
            Scope::new(
                ScopeName::new("domain").unwrap(),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let deps = vec![ScopeDep::new(
            Some("no-domain-to-infra".to_string()),
            ScopeName::new("domain").unwrap(),
            vec![ScopeName::new("infra").unwrap()],
            "Domain must not depend on infra.".to_string(),
            Some("ARCHITECTURE.md L10".to_string()),
            Severity::Error,
        )];
        Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap())
    }

    #[test]
    fn scope_dep_detects_forbidden_dependency() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
        assert_eq!(violations[0].rule, "no-domain-to-infra");
        assert_eq!(violations[0].severity, Severity::Error);
        assert!(violations[0].message.contains("domain"));
        assert!(violations[0].message.contains("infra"));
        assert_eq!(
            violations[0].doc_ref.as_deref(),
            Some("ARCHITECTURE.md L10")
        );
    }

    #[test]
    fn scope_dep_allows_same_scope_dependency() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use crate::domain::entity::User;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    #[test]
    fn scope_dep_allows_external_crate() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use sqlx::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    #[test]
    fn scope_dep_skips_file_not_in_any_scope() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx("src/handlers/api.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    #[test]
    fn scope_dep_allows_reverse_direction() {
        // infra -> domain is allowed (only domain -> infra is denied)
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use crate::domain::entity::User;";
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    #[test]
    fn scope_dep_detects_grouped_forbidden() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use crate::infra::{db::Pool, cache::Redis};";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 2);
    }

    #[test]
    fn scope_dep_mixed_allowed_and_denied() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        // domain -> domain is OK, domain -> infra is denied
        let code = "use crate::domain::entity::User;\nuse crate::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("infra"));
    }

    #[test]
    fn scope_dep_detects_inline_expr_path() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "fn f() { crate::infra::db::connect(); }";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("crate::infra::db::connect"));
    }

    #[test]
    fn scope_dep_detects_inline_type_position() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "fn f(db: crate::infra::db::Pool) {}";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("crate::infra::db::Pool"));
    }

    #[test]
    fn scope_dep_inline_allows_same_scope() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "fn f() { crate::domain::entity::User::new(); }";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    #[test]
    fn scope_dep_check_inline_false_skips_inline_path() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("domain").unwrap(),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let deps = vec![ScopeDep::new(
            Some("no-domain-to-infra".to_string()),
            ScopeName::new("domain").unwrap(),
            vec![ScopeName::new("infra").unwrap()],
            "Domain must not depend on infra.".to_string(),
            None,
            Severity::Error,
        )
        .with_check_inline(false)];
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        // The inline path is skipped, but the `use` import is still flagged.
        let code = "use crate::infra::db::Pool;\nfn f() { crate::infra::db::connect(); }";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("crate::infra::db::Pool"));
    }

    #[test]
    fn scope_dep_without_name_uses_fallback() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("domain").unwrap(),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let deps = vec![ScopeDep::new(
            None, // no explicit name
            ScopeName::new("domain").unwrap(),
            vec![ScopeName::new("infra").unwrap()],
            "Domain must not depend on infra.".to_string(),
            None,
            Severity::Error,
        )];
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].rule, "deny-scope-dep:domain");
    }

    // ── resolve_target_scopes: mod.rs fallback ──

    #[test]
    fn scope_dep_detects_mod_rs_layout() {
        // Scope uses "src/infra/**" which should match both
        // "src/infra/db.rs" and "src/infra/db/mod.rs".
        // When use path is `crate::infra::db::Pool`, resolve_target_scopes
        // tries "src/infra/db/Pool.rs" first, then "src/infra/db/Pool/mod.rs".
        // Both should match the "src/infra/**" glob.
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        // This simulates a module that uses mod.rs convention
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 1);
    }

    #[test]
    fn resolve_target_scopes_external_crate_returns_empty() {
        let config = make_scope_dep_config();
        let scopes = resolve_target_scopes(&config, Path::new(""), "sqlx::Pool");
        assert!(scopes.is_empty());
    }

    #[test]
    fn resolve_target_scopes_self_path_returns_empty() {
        let config = make_scope_dep_config();
        let scopes = resolve_target_scopes(&config, Path::new(""), "self::utils::helper");
        assert!(scopes.is_empty());
    }

    /// The candidates are built under the crate root, so the same path
    /// resolves to a different scope (or none) per package.
    #[test]
    fn resolve_target_scopes_is_relative_to_the_crate_root() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("a-infra").unwrap(),
                vec![GlobPattern::new("crates/a/src/infra/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("b-infra").unwrap(),
                vec![GlobPattern::new("crates/b/src/infra/**").unwrap()],
            ),
        ];
        let config = DeclarativeConfig::new(scopes, vec![], vec![], vec![]).unwrap();
        let names = |crate_root: &str| -> Vec<String> {
            resolve_target_scopes(&config, Path::new(crate_root), "crate::infra::db::Pool")
                .iter()
                .map(|s| s.as_str().to_string())
                .collect()
        };

        assert_eq!(names("crates/a"), vec!["a-infra"]);
        assert_eq!(names("crates/b"), vec!["b-infra"]);
        assert!(names("").is_empty());
        assert!(names("crates/c").is_empty());
    }

    // ── rewrite_relative_path ──

    #[test]
    fn rewrite_self_path_prepends_current_module() {
        let current = vec!["domain".to_string(), "service".to_string()];
        assert_eq!(
            rewrite_relative_path("self::helpers::f", &current).as_deref(),
            Some("crate::domain::service::helpers::f")
        );
    }

    #[test]
    fn rewrite_double_super_climbs_two_levels() {
        let current = vec!["domain".to_string(), "service".to_string()];
        assert_eq!(
            rewrite_relative_path("super::super::infra::db::Pool", &current).as_deref(),
            Some("crate::infra::db::Pool")
        );
    }

    #[test]
    fn rewrite_super_above_crate_root_is_none() {
        let current = vec!["domain".to_string()];
        assert!(rewrite_relative_path("super::super::infra::db::Pool", &current).is_none());
    }

    // ── resolve_relative_target_scopes ──

    /// Direct (non-end-to-end) check that resolution, not just same-scope
    /// coincidence, is what makes a single `super::` from
    /// `src/domain/service.rs` land in `domain`: it must resolve to the
    /// scope `domain` specifically, not merely "no edge/violation".
    #[test]
    fn resolve_relative_target_scopes_single_super_resolves_to_domain() {
        let config = make_scope_dep_config();
        let current_module = vec!["domain".to_string(), "service".to_string()];
        let scopes = resolve_relative_target_scopes(
            &config,
            Path::new(""),
            Some(&current_module),
            "super::entity::User",
        );
        let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
        assert_eq!(names, vec!["domain"]);
    }

    #[test]
    fn resolve_relative_target_scopes_none_current_module_is_unresolved() {
        let config = make_scope_dep_config();
        assert!(
            resolve_relative_target_scopes(&config, Path::new(""), None, "self::helpers::f")
                .is_empty(),
            "a self::/super:: path with no current module (file outside src/, or src/bin/) \
             must not resolve"
        );
    }

    // ── acceptance: self:: / super:: resolution (issue #5) ──

    /// Acceptance 1: `use super::super::infra::db::Pool;` in
    /// `src/domain/service.rs` resolves to `crate::infra::db::Pool`
    /// (two `super`s from `crate::domain::service`) and is reported by
    /// `[[deny-scope-dep]] from = "domain" to = ["infra"]`.
    #[test]
    fn scope_dep_detects_double_super_use_path() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use super::super::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
        assert!(violations[0]
            .message
            .contains("super::super::infra::db::Pool"));
        assert!(violations[0].message.contains("infra"));
    }

    /// Acceptance 2: `use self::helpers::f;` in `src/domain/mod.rs`
    /// resolves to `crate::domain::helpers::f` — scope `domain`, same as the
    /// file's own scope — so it produces no violation.
    #[test]
    fn scope_dep_self_path_same_scope_is_allowed() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "use self::helpers::f;";
        let ctx = make_ctx("src/domain/mod.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    /// Bonus acceptance case: an inline `super::` path (not just a `use`
    /// item) is resolved and checked the same way. Two `super`s, exactly as
    /// in acceptance 1's `use` case: from `crate::domain::service` one
    /// `super` lands on `crate::domain`, two on the crate root, where
    /// `infra` is a real sibling scope of `domain`.
    #[test]
    fn scope_dep_detects_inline_super_path() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "fn f() { super::super::infra::db::connect(); }";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0]
            .message
            .contains("super::super::infra::db::connect"));
    }

    /// `self::` / `super::` inside an inline `mod` block resolve relative to
    /// that inline module, not the file's own module: three `super`s are
    /// needed here to reach the crate root (one for `wiring`, one for
    /// `service`, one for `domain`), proving the mod stack is tracked.
    #[test]
    fn scope_dep_super_climbs_relative_to_inline_mod() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "mod wiring {\n    use super::super::super::infra::db::Pool;\n}\n";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("infra"));
    }

    /// `self::` inside an inline `mod` block still resolves within the same
    /// file's scope (`domain`), so it stays allowed.
    #[test]
    fn scope_dep_self_path_inside_inline_mod_stays_in_scope() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "mod wiring {\n    use self::helpers::f;\n}\n";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty());
    }

    /// A bodyless `mod helpers;` declaration must not push onto the mod
    /// stack: it has no content for `super::`/`self::` inside it to be
    /// relative to. A following sibling `use` at file level must still
    /// resolve against the *file's* module, not get stuck one level deep.
    #[test]
    fn scope_dep_bodyless_mod_declaration_does_not_affect_following_use() {
        let config = make_scope_dep_config();
        let rule = ScopeDepRule::new(config);
        let code = "mod helpers;\nuse super::super::infra::db::Pool;\n";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    /// A `super::` that would climb above the crate root resolves to no
    /// scope, so no violation fires even though a same-named
    /// `[[deny-scope-dep]]` would otherwise catch a reference to `infra`.
    #[test]
    fn scope_dep_super_above_crate_root_is_unresolved() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("root").unwrap(),
                vec![GlobPattern::new("src/*.rs").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let deps = vec![ScopeDep::new(
            Some("no-root-to-infra".to_string()),
            ScopeName::new("root").unwrap(),
            vec![ScopeName::new("infra").unwrap()],
            "Root must not depend on infra.".to_string(),
            None,
            Severity::Error,
        )];
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        // src/lib.rs's module is the crate root ([]); one `super::` from
        // there has nothing to climb above, and must not resolve.
        let code = "use super::infra::db::Pool;";
        let ctx = make_ctx("src/lib.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    // ── suppression ──

    fn check_domain(code: &str) -> Vec<Violation> {
        let rule = ScopeDepRule::new(make_scope_dep_config());
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);
        rule.check(&ctx, &ast)
    }

    #[test]
    fn suppress_attribute_on_the_use_item() {
        let code =
            "#[arch_lint::allow(no_domain_to_infra, reason = \"bootstrap\")]\nuse crate::infra::db::Pool;";
        assert!(check_domain(code).is_empty());
    }

    /// Acceptance 1/2 (kebab-attribute-allow): `allow(deny-scope-dep)` by
    /// kind name, in attribute form, suppresses the violation — the
    /// `snake_case` spelling (`deny_scope_dep`, below) and the code
    /// (`ALD003`, below) are the regression check that the fix did not
    /// disturb what already worked.
    #[test]
    fn suppress_attribute_by_kind_user_and_code_names() {
        for name in [
            "deny-scope-dep",
            "deny_scope_dep",
            "no-domain-to-infra",
            "ALD003",
        ] {
            let code = format!(
                "#[arch_lint::allow({name}, reason = \"bootstrap\")]\nuse crate::infra::db::Pool;"
            );
            assert!(
                check_domain(&code).is_empty(),
                "allow({name}) as an attribute should suppress the violation"
            );
        }
    }

    #[test]
    fn suppress_attribute_on_enclosing_fn_for_inline_path() {
        let code = "#[arch_lint::allow(deny_scope_dep, reason = \"bootstrap\")]\nfn wire() {\n    crate::infra::db::connect();\n}";
        assert!(check_domain(code).is_empty());
    }

    #[test]
    fn suppress_attribute_on_enclosing_mod() {
        let code = "#[arch_lint::allow(ALD003, reason = \"bootstrap\")]\nmod wiring {\n    use crate::infra::db::Pool;\n}";
        assert!(check_domain(code).is_empty());
    }

    #[test]
    fn suppress_comment_by_kind_user_and_code_names() {
        for name in ["deny-scope-dep", "no-domain-to-infra", "ALD003"] {
            let code = format!(
                "// arch-lint: allow({name}) reason=\"bootstrap\"\nuse crate::infra::db::Pool;"
            );
            assert!(
                check_domain(&code).is_empty(),
                "allow({name}) should suppress the violation"
            );
        }
    }

    #[test]
    fn comment_without_reason_on_error_rule_warns_instead() {
        let code = "// arch-lint: allow(no-domain-to-infra)\nuse crate::infra::db::Pool;";
        let violations = check_domain(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].rule, "no-domain-to-infra");
        assert!(violations[0].message.contains("missing required reason"));
    }

    /// Acceptance 4 of the trailing-allow-comment fix: the same
    /// missing-reason warning fires for the trailing form of the comment.
    #[test]
    fn trailing_comment_without_reason_on_error_rule_warns_instead() {
        let code = "use crate::infra::db::Pool; // arch-lint: allow(no-domain-to-infra)";
        let violations = check_domain(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].rule, "no-domain-to-infra");
        assert!(violations[0].message.contains("missing required reason"));
    }

    #[test]
    fn user_name_allow_does_not_suppress_a_sibling_rule() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("domain").unwrap(),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let deps = vec![
            ScopeDep::new(
                Some("no-domain-to-infra".to_string()),
                ScopeName::new("domain").unwrap(),
                vec![ScopeName::new("infra").unwrap()],
                "Domain must not depend on infra.".to_string(),
                None,
                Severity::Error,
            ),
            ScopeDep::new(
                Some("domain-stays-pure".to_string()),
                ScopeName::new("domain").unwrap(),
                vec![ScopeName::new("infra").unwrap()],
                "Domain stays pure.".to_string(),
                None,
                Severity::Error,
            ),
        ];
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        let code =
            "#[arch_lint::allow(no_domain_to_infra, reason = \"bootstrap\")]\nuse crate::infra::db::Pool;";
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].rule, "domain-stays-pure");
    }

    // ── inline paths through the names a `use` binds ──

    fn scope(name: &str, globs: &[&str]) -> Scope {
        Scope::new(
            ScopeName::new(name).unwrap(),
            globs.iter().map(|g| GlobPattern::new(g).unwrap()).collect(),
        )
    }

    /// A `domain` rule named `rule` that denies the scopes `to`.
    fn deny(rule: &str, to: &[&str]) -> ScopeDep {
        ScopeDep::new(
            Some(rule.to_string()),
            ScopeName::new("domain").unwrap(),
            to.iter().map(|t| ScopeName::new(t).unwrap()).collect(),
            "Domain must not depend on infra.".to_string(),
            None,
            Severity::Error,
        )
    }

    fn check_with(scopes: Vec<Scope>, deps: Vec<ScopeDep>, code: &str) -> Vec<Violation> {
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        let ctx = make_ctx("src/domain/service.rs", code);
        let ast = parse_file(code);
        rule.check(&ctx, &ast)
    }

    /// `domain` files against one `infra` scope made of `infra_globs`.
    fn check_infra(infra_globs: &[&str], code: &str) -> Vec<Violation> {
        check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("infra", infra_globs),
            ],
            vec![deny("no-domain-to-infra", &["infra"])],
            code,
        )
    }

    /// A scope narrower than the module the file imports: `use crate::infra;`
    /// reaches no scope, `crate::infra::db::connect` does.
    const NARROW: &[&str] = &["src/infra/db/**"];

    const IMPORT_THEN_CALL: &str = "use crate::infra;\nfn f() { infra::db::connect(); }";

    /// (a) The inline path is the only reference the scope rule can see: the
    /// `use` line stops at `crate::infra`.
    #[test]
    fn inline_path_through_an_imported_module_reaches_a_narrower_scope() {
        let violations = check_infra(NARROW, IMPORT_THEN_CALL);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 2);
        assert_eq!(
            violations[0].message,
            "Domain must not depend on infra.: `infra::db::connect` \
             (resolves to `crate::infra::db::connect`) \
             (scope `domain` \u{2192} scope `infra`)"
        );
    }

    /// (b)
    #[test]
    fn renamed_import_is_followed_for_scope_rules() {
        let code = "use crate::infra as i;\nfn f() { i::db::connect(); }";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0]
            .message
            .contains("`i::db::connect` (resolves to `crate::infra::db::connect`)"));
    }

    /// (c) `{self}` binds the module name, which is what makes
    /// `infra::db::connect` resolvable.
    #[test]
    fn self_in_a_group_is_followed_for_scope_rules() {
        let code = "use crate::infra::{self};\nfn f() { infra::db::connect(); }";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0]
            .message
            .contains("(resolves to `crate::infra::db::connect`)"));
    }

    /// (d) When the `use` line already reaches the scope, it is the one report
    /// and the name used after it adds none: the count does not change.
    #[test]
    fn use_line_that_reaches_the_scope_is_the_only_report() {
        let violations = check_infra(&["src/infra/**"], IMPORT_THEN_CALL);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
        assert!(!violations[0].message.contains("resolves to"));
    }

    /// (e) A name the file declares itself is not an import.
    #[test]
    fn item_declared_in_the_file_hides_the_import() {
        let code = "use crate::infra;\nfn f() {\n    mod infra { pub mod db { pub fn connect() {} } }\n    infra::db::connect();\n}";
        assert!(check_infra(NARROW, code).is_empty());
    }

    /// (f) An import in a fn body binds until the body ends.
    #[test]
    fn use_inside_a_fn_body_binds_until_the_body_ends_for_scope_rules() {
        let code =
            "fn f() { use crate::infra; infra::db::connect(); }\nfn g() { infra::db::connect(); }";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
    }

    /// (g)
    #[test]
    fn check_inline_false_does_not_follow_the_import_either() {
        let config_deps = vec![deny("no-domain-to-infra", &["infra"]).with_check_inline(false)];
        let violations = check_with(
            vec![scope("domain", &["src/domain/**"]), scope("infra", NARROW)],
            config_deps,
            IMPORT_THEN_CALL,
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    /// (h) The binding is made in the inline `mod`, so its `super::` climbs
    /// from there: three levels reach the crate root from
    /// `crate::domain::service::wiring`, and two would not.
    #[test]
    fn super_in_an_import_is_rewritten_against_the_inline_mod() {
        let code = "mod wiring {\n    use super::super::super::infra;\n    fn f() { infra::db::connect(); }\n}\n";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 3);
        assert!(violations[0]
            .message
            .contains("(resolves to `crate::infra::db::connect`)"));
    }

    /// (j) An allow on the `use` line covers the places the name is used.
    #[test]
    fn allow_on_the_use_line_does_not_turn_red_where_the_name_is_used() {
        let by_attribute = format!(
            "#[arch_lint::allow(no_domain_to_infra, reason = \"wiring\")]\n{IMPORT_THEN_CALL}"
        );
        assert!(check_infra(&["src/infra/**"], &by_attribute).is_empty());

        let by_comment = format!(
            "// arch-lint: allow(no-domain-to-infra) reason=\"wiring\"\n{IMPORT_THEN_CALL}"
        );
        assert!(check_infra(&["src/infra/**"], &by_comment).is_empty());
    }

    /// (k) Two scopes that do not overlap (`*` of a glob matches `/`, so the
    /// module file is named exactly): the `use` line reaches `infra` and an
    /// allow suppresses it, the inline path reaches `infra-db` only. One rule
    /// denies both, so the `use` line has decided for it.
    #[test]
    fn rule_that_denies_the_scope_the_use_line_reached_has_decided() {
        let violations = check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("infra", &["src/infra/mod.rs"]),
                scope("infra-db", &["src/infra/db/**"]),
            ],
            vec![deny("no-domain-to-infra", &["infra", "infra-db"])],
            &format!(
                "// arch-lint: allow(no-domain-to-infra) reason=\"wiring\"\n{IMPORT_THEN_CALL}"
            ),
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    /// (k2) The import is judged per rule: a rule that does not deny `infra`
    /// has not decided anything on the `use` line.
    #[test]
    fn rule_that_does_not_deny_the_scope_the_use_line_reached_has_not_decided() {
        let violations = check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("infra", &["src/infra/mod.rs"]),
                scope("infra-db", &["src/infra/db/**"]),
            ],
            vec![
                deny("deny-infra", &["infra"]),
                deny("deny-infra-db", &["infra-db"]),
            ],
            IMPORT_THEN_CALL,
        );

        assert_eq!(violations.len(), 2, "{violations:#?}");
        let on_use_line: Vec<&str> = violations
            .iter()
            .filter(|v| v.location.line == 1)
            .map(|v| v.rule.as_str())
            .collect();
        let on_inline_path: Vec<&str> = violations
            .iter()
            .filter(|v| v.location.line == 2)
            .map(|v| v.rule.as_str())
            .collect();
        assert_eq!(on_use_line, ["deny-infra"]);
        assert_eq!(on_inline_path, ["deny-infra-db"]);
    }

    /// (l) Limitation, pinned: `UseBindings` tracks the type namespace only
    /// and the first import of a name stands, so `db` is the function module
    /// of `app` here and the reference into `infra` is missed. Swapped, it is
    /// found.
    #[test]
    fn first_import_of_a_name_wins_for_scope_rules() {
        let check = |code: &str| {
            check_with(
                vec![
                    scope("domain", &["src/domain/**"]),
                    scope("infra", &["src/infra/db/pool/**"]),
                    scope("app", &["src/app/**"]),
                ],
                vec![deny("no-domain-to-infra", &["infra"])],
                code,
            )
        };

        let app_first =
            "use crate::app::db;\nuse crate::infra::db;\nfn f() { db::pool::connect(); }";
        assert!(check(app_first).is_empty());

        let infra_first =
            "use crate::infra::db;\nuse crate::app::db;\nfn f() { db::pool::connect(); }";
        assert_eq!(check(infra_first).len(), 1);
    }

    /// (m) `extern crate self` is the crate root, so a name bound in an inline
    /// `mod` resolves from there and not from that `mod`. Bound at the top of
    /// a file that is not the crate root, the name is not visible inside a
    /// `mod` (lookup stops at a module), so nothing resolves. (In a crate root
    /// Rust adds it to the extern prelude, which `UseBindings` does not
    /// follow.)
    #[test]
    fn extern_crate_self_resolves_from_the_crate_root() {
        let declared_in_the_mod = "mod wiring {\n    extern crate self as me;\n    fn f() { me::infra::db::connect(); }\n}\n";
        let violations = check_domain(declared_in_the_mod);
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0]
            .message
            .contains("`me::infra::db::connect` (resolves to `crate::infra::db::connect`)"));

        let declared_at_the_top =
            "extern crate self as me;\nmod wiring {\n    fn f() { me::infra::db::connect(); }\n}\n";
        assert!(check_domain(declared_at_the_top).is_empty());
    }

    /// (n) Which items open an allow scope is decided once, by
    /// `ItemScope::of`: `fn`, `impl`, `mod` and `trait` all do.
    #[test]
    fn allow_on_a_trait_opens_a_scope_like_fn_impl_and_mod() {
        let allow = "#[arch_lint::allow(deny_scope_dep, reason = \"wiring\")]";
        let call = "crate::infra::db::connect();";

        let on_fn = format!("{allow}\nfn f() {{ {call} }}");
        assert!(check_domain(&on_fn).is_empty(), "{on_fn}");

        let on_impl = format!("struct S;\n{allow}\nimpl S {{ fn f() {{ {call} }} }}");
        assert!(check_domain(&on_impl).is_empty(), "{on_impl}");

        let on_mod = format!("{allow}\nmod m {{ fn f() {{ {call} }} }}");
        assert!(check_domain(&on_mod).is_empty(), "{on_mod}");

        let on_trait = format!("{allow}\ntrait T {{ fn f() {{ {call} }} }}");
        assert!(check_domain(&on_trait).is_empty(), "{on_trait}");
    }

    const DEFAULT_METHOD_TRAIT: &str =
        "pub trait Sync {\n    fn run(&self) {\n        crate::infra::db::connect();\n    }\n}";

    /// Issue #32: an allow on a `trait` covers the paths in its default methods.
    #[test]
    fn trait_allow_suppresses_a_path_in_a_default_method() {
        let allowed = format!(
            "#[arch_lint::allow(deny_scope_dep, reason = \"wiring\")]\n{DEFAULT_METHOD_TRAIT}"
        );
        assert!(check_domain(&allowed).is_empty(), "{allowed}");

        let violations = check_domain(DEFAULT_METHOD_TRAIT);
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
    }

    #[test]
    fn allow_naming_another_rule_on_a_trait_does_not_suppress() {
        let code =
            format!("#[arch_lint::allow(naming, reason = \"wiring\")]\n{DEFAULT_METHOD_TRAIT}");
        let violations = check_domain(&code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
    }

    #[test]
    fn trait_scope_does_not_reach_a_following_sibling() {
        let code = "#[arch_lint::allow(deny_scope_dep, reason = \"wiring\")]\ntrait T {\n    fn f() { crate::infra::db::connect(); }\n}\nfn g() { crate::infra::db::connect(); }";
        let violations = check_domain(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 5);
    }

    /// A `mod foo;` covers only its own attributes: the path in an attribute of
    /// the declaration is suppressed by the allow on the declaration, so
    /// treating every `mod` alike never makes a per-file rule stricter here.
    #[test]
    fn allow_on_a_bodyless_mod_covers_a_path_in_its_own_attributes() {
        let attribute = "#[crate::infra::db::marker]\nmod foo;";
        let allowed =
            format!("#[arch_lint::allow(deny_scope_dep, reason = \"wiring\")]\n{attribute}");
        assert!(check_domain(&allowed).is_empty(), "{allowed}");

        let violations = check_domain(attribute);
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    /// (p) Limitation, pinned: `use a::{self};` is still the path `a::self`
    /// as a `use` line, so a scope whose glob names the module file exactly is
    /// not reached by it.
    #[test]
    fn group_self_use_line_does_not_reach_a_scope_naming_the_module_file() {
        let violations = check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("infra-mod", &["src/infra/mod.rs"]),
            ],
            vec![deny("no-domain-to-infra", &["infra-mod"])],
            "use crate::infra::{self};",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    /// (r) `Self` is bound to the self type of the `impl`, which is itself an
    /// inline path: it is reported once, at the `impl`, and `Self::connect()`
    /// inside adds nothing.
    #[test]
    fn self_of_an_impl_is_decided_by_the_impl_line() {
        let code =
            "use crate::infra;\nimpl infra::db::Pool {\n    fn f() { Self::connect(); }\n}\n";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 2);
        assert!(violations[0].message.contains("`infra::db::Pool`"));
    }

    /// (r2) A one-segment self type is not an inline path, so the `use` line is
    /// what decided it, and neither the `impl` line nor `Self::connect()`
    /// reports.
    #[test]
    fn self_of_an_impl_with_a_one_segment_type_is_decided_by_the_use_line() {
        let code = "use crate::infra::db::Pool;\nimpl Pool {\n    fn f() { Self::connect(); }\n}\n";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
        assert!(!violations[0].message.contains("resolves to"));
    }

    // ── names a nested `mod` takes from its parent ──

    /// Like `check_with`, for the file `path`.
    fn check_file(
        path: &str,
        scopes: Vec<Scope>,
        deps: Vec<ScopeDep>,
        code: &str,
    ) -> Vec<Violation> {
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        let rule = ScopeDepRule::new(config);
        let ctx = make_ctx(path, code);
        let ast = parse_file(code);
        rule.check(&ctx, &ast)
    }

    /// A nested `mod` takes `infra` from its parent with `use super::`.
    const NESTED_USE_SUPER: &str = "use crate::infra;\nmod m {\n    use super::infra;\n    fn f() { infra::db::connect(); }\n}";

    /// The same, with a glob.
    const NESTED_GLOB_SUPER: &str = "use crate::infra;\nmod tests {\n    use super::*;\n    fn f() { infra::db::connect(); }\n}";

    const RESOLVED_CONNECT: &str = "`infra::db::connect` (resolves to `crate::infra::db::connect`)";

    /// S1 The `use` line of the parent reaches no scope, and the nested `mod`
    /// uses the name it took from it.
    #[test]
    fn nested_mod_follows_the_name_it_takes_with_use_super() {
        let violations = check_infra(NARROW, NESTED_USE_SUPER);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert_eq!(
            violations[0].message,
            "Domain must not depend on infra.: `infra::db::connect` \
             (resolves to `crate::infra::db::connect`) \
             (scope `domain` \u{2192} scope `infra`)"
        );
    }

    /// S2 The parent's `use` line reaches the scope: it is the one report.
    #[test]
    fn parents_use_line_is_the_one_report_for_the_nested_mod() {
        let violations = check_infra(&["src/infra/**"], NESTED_USE_SUPER);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
        assert!(!violations[0].message.contains("resolves to"));
    }

    /// S3 An allow on the parent's `use` line covers the nested `mod`.
    #[test]
    fn allow_on_the_parents_use_line_covers_the_nested_mod() {
        let code = format!(
            "// arch-lint: allow(no-domain-to-infra) reason=\"wiring\"\n{NESTED_USE_SUPER}"
        );
        assert!(check_infra(&["src/infra/**"], &code).is_empty());
    }

    /// S4
    #[test]
    fn nested_mod_follows_the_names_it_takes_with_a_super_glob() {
        let violations = check_infra(NARROW, NESTED_GLOB_SUPER);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0].message.contains(RESOLVED_CONNECT));
    }

    /// S5 The `use` line of the parent decided for `deny-infra` only: the
    /// other rule, which denies the narrower scope, reports where it is used.
    #[test]
    fn parents_use_line_decides_per_rule_for_the_nested_mod() {
        let violations = check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("infra", &["src/infra/mod.rs"]),
                scope("infra-db", &["src/infra/db/**"]),
            ],
            vec![
                deny("deny-infra", &["infra"]),
                deny("deny-infra-db", &["infra-db"]),
            ],
            NESTED_USE_SUPER,
        );

        assert_eq!(violations.len(), 2, "{violations:#?}");
        let on_use_line: Vec<&str> = violations
            .iter()
            .filter(|v| v.location.line == 1)
            .map(|v| v.rule.as_str())
            .collect();
        let on_inline_path: Vec<&str> = violations
            .iter()
            .filter(|v| v.location.line == 4)
            .map(|v| v.rule.as_str())
            .collect();
        assert_eq!(on_use_line, ["deny-infra"]);
        assert_eq!(on_inline_path, ["deny-infra-db"]);
    }

    /// S6 A file in two scopes: the lines that named `infra` reach `app` and
    /// `infra`, neither of which the rule denies, so it is not decided.
    #[test]
    fn lines_that_reach_no_denied_scope_leave_the_nested_mod_undecided() {
        let violations = check_file(
            "src/infra/cache.rs",
            vec![
                scope("app", &["src/**"]),
                scope("infra", &["src/infra/*.rs"]),
                scope("infra-db", &["src/infra/db/**"]),
            ],
            vec![ScopeDep::new(
                Some("no-infra-to-infra-db".to_string()),
                ScopeName::new("infra").unwrap(),
                vec![ScopeName::new("infra-db").unwrap()],
                "Infra must not depend on infra-db.".to_string(),
                None,
                Severity::Error,
            )],
            NESTED_USE_SUPER,
        );

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0].message.contains(RESOLVED_CONNECT));
    }

    /// S8 The parent took `infra` from another file with a relative path: the
    /// nested `mod` has to climb one more level to reach it.
    #[test]
    fn relative_target_of_the_parent_is_lifted_to_the_nested_mod() {
        let code = "use super::super::infra;\nmod m {\n    use super::infra;\n    fn f() { infra::db::connect(); }\n}";
        let violations = check_infra(NARROW, code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0].message.contains(RESOLVED_CONNECT));
    }

    /// S9 `extern crate self` of the parent, seen through a glob.
    #[test]
    fn extern_crate_self_of_the_parent_is_seen_through_a_super_glob() {
        let code = "extern crate self as me;\nmod wiring {\n    use super::*;\n    fn f() { me::infra::db::connect(); }\n}\n";
        let violations = check_infra(&["src/infra/**"], code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0]
            .message
            .contains("`me::infra::db::connect` (resolves to `crate::infra::db::connect`)"));
    }

    /// S10 The parent took `helpers` with `use super::`, and so does the
    /// nested `mod`: it is the module the parent's `use` points at
    /// (`crate::domain::helpers`), not a `helpers` under the parent, so a scope
    /// that only the second path reached no longer reports.
    #[test]
    fn use_super_of_a_name_the_parent_took_with_use_super_reaches_the_right_module() {
        let code = "use super::helpers;\nmod m {\n    use super::helpers;\n    fn f() { helpers::x(); }\n}";
        let violations = check_with(
            vec![
                scope("domain", &["src/domain/**"]),
                scope("sh", &["src/domain/service/helpers/x*"]),
            ],
            vec![deny("no-domain-to-sh", &["sh"])],
            code,
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    /// S12 An item of the parent (`pub mod infra;`) is reached as the relative
    /// path to it, which is what a written `super::infra` would be.
    #[test]
    fn parents_mod_is_reached_as_the_relative_path_through_use_super() {
        let code = "pub mod infra;\nmod wiring {\n    use super::infra;\n    fn f() { infra::db::connect(); }\n}";
        let violations = check_root_to_infra_db(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0].message.contains(RESOLVED_CONNECT));
    }

    /// S13 The same item, through a glob.
    #[test]
    fn parents_mod_is_reached_as_the_relative_path_through_a_super_glob() {
        let code = "pub mod infra;\nmod tests {\n    use super::*;\n    fn t() { infra::db::connect(); }\n}";
        let violations = check_root_to_infra_db(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0].message.contains(RESOLVED_CONNECT));
    }

    // ── references to other packages of the project ──

    const DOMAIN_FILE: &str = "crates/app-domain/src/service.rs";

    /// All of `app-infra`'s `src/`.
    const WHOLE_INFRA: &[&str] = &["crates/app-infra/src/**"];

    /// `domain` (everything of `app-domain`) with the rules `deps`, and `infra`
    /// made of `infra_globs`.
    fn cross_config_with(infra_globs: &[&str], deps: Vec<ScopeDep>) -> Arc<DeclarativeConfig> {
        let scopes = vec![
            scope("domain", &["crates/app-domain/**"]),
            scope("infra", infra_globs),
        ];
        Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap())
    }

    /// `domain` must not depend on `infra`.
    fn cross_config(infra_globs: &[&str]) -> Arc<DeclarativeConfig> {
        cross_config_with(infra_globs, vec![deny("no-domain-to-infra", &["infra"])])
    }

    fn check_cross(
        packages: &Packages,
        config: Arc<DeclarativeConfig>,
        path: &str,
        code: &str,
    ) -> Vec<Violation> {
        let rule = ScopeDepRule::new(config);
        let ctx = make_ctx_in(packages, path, code);
        rule.check(&ctx, &parse_file(code))
    }

    /// `code` in a file of `app-domain`, which depends on `app-infra` by name.
    fn check_dependent(code: &str) -> Vec<Violation> {
        check_cross(
            &app_packages(INFRA_DEPENDENCY),
            cross_config(WHOLE_INFRA),
            DOMAIN_FILE,
            code,
        )
    }

    // ── a library that is not in `src/` (`[lib] path`) ──

    /// The files of `crates/app`, whose `[lib] path` is `lib_path`: `domain` is
    /// `domain_glob`, which must not depend on `infra`, `infra_glob`.
    fn check_app(
        lib_path: &str,
        (domain_glob, infra_glob): (&str, &str),
        path: &str,
        code: &str,
    ) -> Vec<Violation> {
        let app = package_manifest("app", &format!("\n[lib]\npath = \"{lib_path}\"\n"));
        let packages = link_packages(&[("", VIRTUAL_ROOT), ("crates/app", app.as_str())]);
        let scopes = vec![
            scope("domain", &[domain_glob]),
            scope("infra", &[infra_glob]),
        ];
        let deps = vec![deny("no-domain-to-infra", &["infra"])];
        let config = Arc::new(DeclarativeConfig::new(scopes, vec![], vec![], deps).unwrap());
        check_cross(&packages, config, path, code)
    }

    /// `domain` and `infra` are directories of the library of `crates/app`,
    /// which is `lib/lib.rs`.
    const LIB_PATH_SCOPES: (&str, &str) = ("crates/app/lib/domain/**", "crates/app/lib/infra/**");

    const LIB_PATH_DOMAIN_FILE: &str = "crates/app/lib/domain/mod.rs";

    /// `crate::` is the library, whose directory is the one of its crate root
    /// file.
    #[test]
    fn crate_path_resolves_under_lib_path() {
        let violations = check_app(
            "lib/lib.rs",
            LIB_PATH_SCOPES,
            LIB_PATH_DOMAIN_FILE,
            "use crate::infra::db;",
        );

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
        assert_eq!(violations[0].location.line, 1);
    }

    #[test]
    fn super_and_self_paths_resolve_under_lib_path() {
        // `lib/domain/mod.rs` is `crate::domain`: its `super` is the crate root.
        let through_super = check_app(
            "lib/lib.rs",
            LIB_PATH_SCOPES,
            LIB_PATH_DOMAIN_FILE,
            "use super::infra::db;",
        );
        assert_eq!(through_super.len(), 1, "{through_super:#?}");

        // Its `self` stays in `domain`.
        let through_self = check_app(
            "lib/lib.rs",
            LIB_PATH_SCOPES,
            LIB_PATH_DOMAIN_FILE,
            "use self::helpers::f;",
        );
        assert!(through_self.is_empty(), "{through_self:#?}");
    }

    /// A file of a binary in `src/` resolves `crate::` against the library, and
    /// has no module path for `self::` to start from.
    #[test]
    fn binary_beside_a_lib_path_resolves_crate_but_not_self() {
        let code = "use crate::infra::db;\nuse self::infra::db;";
        let violations = check_app(
            "lib/lib.rs",
            ("crates/app/src/**", "crates/app/lib/infra/**"),
            "crates/app/src/main.rs",
            code,
        );

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
    }

    /// A library outside the package has no module to reach: `crate::` paths
    /// of the package are not looked up in `src/`.
    #[test]
    fn library_outside_the_package_reaches_nothing() {
        let code = "use crate::infra::db;";
        let scopes = ("crates/app/src/domain/**", "crates/app/src/infra/**");
        let path = "crates/app/src/domain/a.rs";

        let inside = check_app("src/lib.rs", scopes, path, code);
        assert_eq!(inside.len(), 1, "{inside:#?}");

        let outside = check_app("../x/lib.rs", scopes, path, code);
        assert!(outside.is_empty(), "{outside:#?}");
    }

    /// The package that is referred to by name has its library where its
    /// `[lib] path` says.
    #[test]
    fn dependency_with_a_lib_path_is_reached() {
        let domain = package_manifest("app-domain", INFRA_DEPENDENCY);
        let infra = package_manifest("app-infra", "\n[lib]\npath = \"lib/lib.rs\"\n");
        let packages = link_packages(&[
            ("", VIRTUAL_ROOT),
            ("crates/app-domain", domain.as_str()),
            ("crates/app-infra", infra.as_str()),
        ]);
        let config = cross_config(&["crates/app-infra/lib/**"]);

        let violations = check_cross(&packages, config, DOMAIN_FILE, "use app_infra::db::Pool;");

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
    }

    /// A file of a library in `lib/` sees the dependencies of its package.
    #[test]
    fn file_under_lib_path_follows_its_dependencies() {
        let domain = package_manifest(
            "app-domain",
            &format!("\n[lib]\npath = \"lib/lib.rs\"\n{INFRA_DEPENDENCY}"),
        );
        let infra = package_manifest("app-infra", "");
        let packages = link_packages(&[
            ("", VIRTUAL_ROOT),
            ("crates/app-domain", domain.as_str()),
            ("crates/app-infra", infra.as_str()),
        ]);

        let violations = check_cross(
            &packages,
            cross_config(WHOLE_INFRA),
            "crates/app-domain/lib/a.rs",
            "fn f() { app_infra::db::connect(); }",
        );

        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    #[test]
    fn use_of_another_package_reaches_its_scope() {
        let violations = check_dependent("use app_infra::db::Pool;");

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, SCOPE_DEP_CODE);
        assert!(violations[0].message.contains("`app_infra::db::Pool`"));
        assert_eq!(violations[0].location.line, 1);
    }

    #[test]
    fn inline_path_of_another_package_reaches_its_scope() {
        let code = "fn f() { app_infra::db::connect(); }";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0].message.contains("`app_infra::db::connect`"));
        assert!(!violations[0].message.contains("resolves to"));

        let config = cross_config_with(
            WHOLE_INFRA,
            vec![deny("no-domain-to-infra", &["infra"]).with_check_inline(false)],
        );
        let unchecked = check_cross(&app_packages(INFRA_DEPENDENCY), config, DOMAIN_FILE, code);
        assert!(unchecked.is_empty(), "{unchecked:#?}");
    }

    /// The path through a name bound to the package is reported where it is
    /// written; the `use` line, which is only the package, reaches nothing.
    #[test]
    fn name_bound_to_another_package_is_followed_for_the_path_through_it() {
        let violations =
            check_dependent("use app_infra as infra;\nfn f() { infra::db::connect(); }");

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 2);
        assert!(violations[0]
            .message
            .contains("`infra::db::connect` (resolves to `app_infra::db::connect`)"));
    }

    /// The `use` line decided the dependency: it is the one report, and an
    /// allow on it covers the places the name is used.
    #[test]
    fn use_line_of_another_package_decides_for_the_name_it_binds() {
        let code = "use app_infra::db;\nfn f() { db::connect(); }";
        let violations = check_dependent(code);
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);

        let allowed =
            format!("#[arch_lint::allow(no_domain_to_infra, reason = \"wiring\")]\n{code}");
        assert!(check_dependent(&allowed).is_empty());
    }

    /// A `mod` of the file is that name, not a package.
    #[test]
    fn mod_of_the_file_is_not_the_package_of_that_name() {
        let code = "mod app_infra { pub mod db { pub fn connect() {} } }\nfn f() { app_infra::db::connect(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// A leading `::` always names a crate, even when the file has a `mod`
    /// of that name.
    #[test]
    fn leading_colon_path_is_the_package() {
        let violations = check_dependent("fn f() { ::app_infra::db::connect(); }");
        assert_eq!(violations.len(), 1, "{violations:#?}");

        let with_mod = "mod app_infra {}\nfn f() { ::app_infra::db::connect(); }";
        assert_eq!(check_dependent(with_mod).len(), 1);
    }

    #[test]
    fn extern_crate_binds_the_package() {
        let code = "extern crate app_infra as infra;\nfn f() { infra::db::connect(); }";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert!(violations[0]
            .message
            .contains("`infra::db::connect` (resolves to `app_infra::db::connect`)"));
    }

    /// A name that is not a dependency of the package reaches nothing.
    #[test]
    fn a_name_that_is_no_dependency_reaches_nothing() {
        let code = "use serde::Serialize;\nfn f() { serde::to_string(); other::x(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// A package of edition 2015 does not read a use path as a crate.
    #[test]
    fn edition_2015_follows_nothing() {
        let domain = format!("[package]\nname = \"app-domain\"\n{INFRA_DEPENDENCY}");
        let infra = package_manifest("app-infra", "");
        let packages = link_packages(&[
            ("", VIRTUAL_ROOT),
            ("crates/app-domain", domain.as_str()),
            ("crates/app-infra", infra.as_str()),
        ]);

        let code = "use app_infra::db::Pool;\nfn f() { app_infra::db::connect(); }";
        let violations = check_cross(&packages, cross_config(WHOLE_INFRA), DOMAIN_FILE, code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn use_line_that_is_only_the_package_reaches_no_scope() {
        assert!(check_dependent("use app_infra as infra;").is_empty());
        assert!(check_dependent("use app_infra;").is_empty());
    }

    /// A build dependency is not seen from `src/`, and a name the build script
    /// declares itself is that name.
    #[test]
    fn build_dependency_is_not_seen_from_src() {
        let packages =
            app_packages("\n[build-dependencies]\napp-infra = { path = \"../app-infra\" }\n");
        let code = "use app_infra::db::Pool;";

        let from_src = check_cross(&packages, cross_config(WHOLE_INFRA), DOMAIN_FILE, code);
        assert!(from_src.is_empty(), "{from_src:#?}");

        let from_build = check_cross(
            &packages,
            cross_config(WHOLE_INFRA),
            "crates/app-domain/build.rs",
            code,
        );
        assert_eq!(from_build.len(), 1, "{from_build:#?}");

        // A build script that declares a `mod` of the name of its build
        // dependency: the name is the `mod`, not the dependency.
        let with_mod = "mod app_infra;\nuse app_infra::db::Pool;";
        let from_mod = check_cross(
            &packages,
            cross_config(WHOLE_INFRA),
            "crates/app-domain/build.rs",
            with_mod,
        );
        assert!(from_mod.is_empty(), "{from_mod:#?}");
    }

    /// A `mod` under a `cfg` is a name of the file whatever the `cfg` is,
    /// even when a dependency of another platform has that name.
    #[test]
    fn cfg_mod_hides_a_dependency_of_another_platform() {
        let packages = app_packages(
            "\n[target.'cfg(windows)'.dependencies]\napp-infra = { path = \"../app-infra\" }\n",
        );
        let code = "#[cfg(unix)]\nmod app_infra;\nfn f() { app_infra::db::connect(); }";

        let violations = check_cross(&packages, cross_config(WHOLE_INFRA), DOMAIN_FILE, code);
        assert!(violations.is_empty(), "{violations:#?}");

        // Without the `mod`, the same dependency is followed.
        let without = "fn f() { app_infra::db::connect(); }";
        let violations = check_cross(&packages, cross_config(WHOLE_INFRA), DOMAIN_FILE, without);
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    /// The `mod` of the parent seen through `use super::*;` is that name
    /// of the package itself, which stays inside the scope of the file.
    #[test]
    fn name_a_child_takes_from_its_parent_is_a_path_of_the_package_itself() {
        let code = "mod app_infra;\nmod tests {\n    use super::*;\n    fn t() { app_infra::db::connect(); }\n}";
        assert!(check_dependent(code).is_empty());
    }

    #[test]
    fn glob_of_the_crates_own_modules_hides_the_name() {
        let code = "use crate::helpers::*;\nfn f() { app_infra::db::connect(); }";
        assert!(check_dependent(code).is_empty());
    }

    #[test]
    fn group_self_and_a_second_use_each_reach_their_scope() {
        let config = cross_config(&[
            "crates/app-infra/src/db/**",
            "crates/app-infra/src/cache/**",
        ]);
        let code = "use app_infra::{self, db};\nuse app_infra::cache;";
        let violations = check_cross(&app_packages(INFRA_DEPENDENCY), config, DOMAIN_FILE, code);

        assert_eq!(violations.len(), 2, "{violations:#?}");
        let lines: Vec<usize> = violations.iter().map(|v| v.location.line).collect();
        assert_eq!(lines, [1, 2]);
    }

    /// A dev dependency is seen from `tests/` and not from `src/`.
    #[test]
    fn dev_dependency_is_seen_from_tests_only() {
        let packages =
            app_packages("\n[dev-dependencies]\napp-infra = { path = \"../app-infra\" }\n");
        let code = "use app_infra::db::Pool;";

        let from_src = check_cross(&packages, cross_config(WHOLE_INFRA), DOMAIN_FILE, code);
        assert!(from_src.is_empty(), "{from_src:#?}");

        let from_tests = check_cross(
            &packages,
            cross_config(WHOLE_INFRA),
            "crates/app-domain/tests/it.rs",
            code,
        );
        assert_eq!(from_tests.len(), 1, "{from_tests:#?}");
    }

    /// The macros of a function body hide nothing.
    #[test]
    fn statement_macros_do_not_hide_the_package() {
        let code = "fn f() {\n    println!(\"x\");\n    assert!(true);\n    tracing::info!(\"y\");\n    app_infra::db::connect();\n}";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 5);
    }

    /// Without packages there are no dependencies to follow.
    #[test]
    fn without_packages_a_name_reaches_nothing() {
        let code = "use app_infra::db::Pool;\nfn f() { app_infra::db::connect(); }";
        let rule = ScopeDepRule::new(cross_config(WHOLE_INFRA));
        let ctx = make_ctx(DOMAIN_FILE, code);

        assert!(rule.check(&ctx, &parse_file(code)).is_empty());
    }

    /// The `use` lines of a module with a glob of the crate's own modules are
    /// followed: rustc stops a `use` line whose first segment a glob and a
    /// dependency both name, so in a file that compiles it is the dependency.
    #[test]
    fn glob_of_the_crates_own_modules_does_not_hide_the_use_line() {
        let code = "use crate::prelude::*;\nuse app_infra::db::Pool;";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 2);
    }

    /// A name bound to the package by a `use` line carries the head the line
    /// had, so the path through `infra` is followed in such a module; the
    /// package written out in code is not, as a glob could bring that name.
    #[test]
    fn glob_of_the_crates_own_modules_does_not_hide_a_name_bound_to_the_package() {
        let code = "use crate::prelude::*;\nuse app_infra as infra;\nfn f() { infra::x(); app_infra::x(); }";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 3);
        assert!(violations[0]
            .message
            .contains("`infra::x` (resolves to `app_infra::x`)"));
    }

    /// The self type of an `impl` is a path as written, and `Self` after it
    /// adds none.
    #[test]
    fn self_type_that_is_a_package_path_is_reported_once() {
        let code = "impl Tr for app_infra::Pool {\n    fn f() { Self::new(); }\n}";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
    }

    /// An `include!` hides every name of its module, the `use` lines included.
    #[test]
    fn include_hides_every_name_of_its_module() {
        let code = "include!(\"gen.rs\");\nuse app_infra::db::Pool;\nfn f() { app_infra::x(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// A glob of an external crate hides nothing.
    #[test]
    fn glob_of_an_external_crate_hides_nothing() {
        let code = "use std::io::prelude::*;\nuse app_infra::db::Pool;\nfn f() { app_infra::db::connect(); }";
        let violations = check_dependent(code);

        let lines: Vec<usize> = violations.iter().map(|v| v.location.line).collect();
        assert_eq!(lines, [2, 3], "{violations:#?}");
    }

    #[test]
    fn glob_of_a_module_of_the_file_hides_the_name() {
        let code = "mod helpers;\nuse helpers::*;\nfn f() { app_infra::db::connect(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// The variants of an enum of the same module bring no module, but a glob
    /// of an imported name might.
    #[test]
    fn glob_of_the_variants_of_an_enum_of_the_file_hides_nothing() {
        let call = "fn f() { app_infra::db::connect(); }";

        let own_enum = format!("enum Kind {{ A, B }}\nuse Kind::*;\n{call}");
        assert_eq!(check_dependent(&own_enum).len(), 1);

        let imported = format!("use crate::model::Kind;\nuse Kind::*;\n{call}");
        assert!(check_dependent(&imported).is_empty());
    }

    #[test]
    fn tests_module_with_a_super_glob_and_an_external_glob_follows_the_package() {
        let code = "mod tests {\n    use super::*;\n    use proptest::prelude::*;\n    fn t() { app_infra::x(); }\n}";
        let violations = check_dependent(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
    }

    /// An item macro hides the names it names, and only those.
    #[test]
    fn item_macro_hides_the_name_it_defines_and_not_the_package() {
        let domain = package_manifest(
            "app-domain",
            "\n[dependencies]\napp-infra = { path = \"../app-infra\" }\nsys = { path = \"../sys\" }\n",
        );
        let infra = package_manifest("app-infra", "");
        let sys = package_manifest("sys", "");
        let packages = link_packages(&[
            ("", VIRTUAL_ROOT),
            ("crates/app-domain", domain.as_str()),
            ("crates/app-infra", infra.as_str()),
            ("crates/sys", sys.as_str()),
        ]);
        let config = cross_config(&["crates/app-infra/src/**", "crates/sys/src/**"]);
        let code = "cfg_if! { if #[cfg(unix)] { mod sys; } }\nfn f() {\n    app_infra::x();\n    sys::x();\n}";

        let violations = check_cross(&packages, config, DOMAIN_FILE, code);
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 3);
        assert!(violations[0].message.contains("`app_infra::x`"));
    }

    /// A name that is only the start of a path in a macro is not hidden, so
    /// the `use` line and the inline path are both followed.
    #[test]
    fn item_macro_that_only_starts_a_path_with_the_package_hides_nothing() {
        let code = "lazy_static! { static ref POOL: app_infra::Pool = app_infra::Pool::new(); }\nuse app_infra::db::Pool;\nfn f() { app_infra::x(); }";
        let violations = check_dependent(code);

        let lines: Vec<usize> = violations.iter().map(|v| v.location.line).collect();
        assert_eq!(lines, [2, 3], "{violations:#?}");
    }

    /// A glob inside an item macro counts as a glob of the crate's own
    /// modules.
    #[test]
    fn item_macro_with_a_glob_inside_hides_the_package() {
        let code = "cfg_if! { if #[cfg(unix)] { mod imp; pub use self::imp::*; } }\nfn f() { app_infra::x(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// The name a macro defines makes a glob of it count.
    #[test]
    fn glob_of_a_name_an_item_macro_defines_hides_the_package() {
        let code = "cfg_if! { if #[cfg(unix)] { mod helpers; } }\nuse helpers::*;\nfn f() { app_infra::x(); }";
        assert!(check_dependent(code).is_empty());
    }

    /// `src/lib.rs` is in `root`, which must not depend on `infra-db`.
    fn check_root_to_infra_db(code: &str) -> Vec<Violation> {
        check_file(
            "src/lib.rs",
            vec![
                scope("root", &["src/lib.rs"]),
                scope("infra-db", &["src/infra/db/**"]),
            ],
            vec![ScopeDep::new(
                Some("no-root-to-infra-db".to_string()),
                ScopeName::new("root").unwrap(),
                vec![ScopeName::new("infra-db").unwrap()],
                "Root must not depend on infra-db.".to_string(),
                None,
                Severity::Error,
            )],
            code,
        )
    }
}
