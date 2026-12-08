//! Collects scope-crossing references into a [`ScopeGraph`].
//!
//! The collector is not a rule: it reports nothing. It runs on the same AST
//! the per-file rules see and records, for every `use` item and inline path
//! that resolves from the file's scope into another declared scope, one
//! [`EdgeSite`] on the edge between the two scopes.
//!
//! Path resolution is the one [`ScopeDepRule`](super::ScopeDepRule) (`ALD003`)
//! uses: `crate::`, `self::` and `super::` paths (the latter two rewritten
//! relative to the file's module, inline `mod` blocks included, exactly as
//! `ScopeDepVisitor` does), resolved against the `x/y.rs` and `x/y/mod.rs`
//! candidates in the source directory of the library of the package the file
//! belongs to (`src/` unless `[lib] path` says otherwise). A path that starts
//! with the name another package under the root has for the referencing
//! package (`use app_infra::db::Pool;`) is resolved against that package's
//! library the same way. Bare paths of the package's own modules, packages outside the
//! root and `pub use` re-exports are not followed. Unlike `ALD003`, the graph
//! records every reference regardless of `check_inline` — rules built on the
//! graph decide what to filter.
//!
//! An inline path is also resolved through the names the file's `use`
//! declarations bind (`use crate::infra;` makes `infra::db::connect()` the
//! path `crate::infra::db::connect`), by the same
//! `scope_dep::resolve_inline_target` `ALD003` uses. The site records the path
//! as written. The names that are not followed are the ones `UseBindings` does
//! not follow (glob imports other than `use super::*;` at the top of a module,
//! re-exports, type aliases, macros); a glob of the crate's own modules and an
//! item macro also keep a path from being taken to start with another package
//! (see `UseBindings`).
//!
//! A name the `use` line itself already recorded a site for adds none where it
//! is used. A graph site carries no rule, so an `allow` on the `use` line
//! cannot be carried to the places the name is used, and adding a site there
//! would make that allow stop working. So with scopes `infra = src/infra/mod.rs`
//! and `infra-db = src/infra/db/**`, a `domain` file with `use crate::infra;`
//! and `infra::db::connect()` gives `domain → infra` (the `use`) and no
//! `domain → infra-db`. The per-file rules decide this per rule, so they do
//! report it. The `use` line has recorded a site for a scope when the file has
//! a scope the graph admits an edge from to it
//! (`ScopeEdgeCollector::sources_for`). A `use` of the file's only scope, or of
//! no scope, records nothing, so the name is resolved where it is used.
//!
//! `allow` directives are still recorded, not acted on, and the collector is
//! rule-agnostic about it: every `// arch-lint: allow(...)` comment on a
//! site's line (or the comment-only line above it) and every
//! `#[arch_lint::allow(...)]` attribute in scope at it (the site's own
//! item, for a `use`, plus every enclosing `mod`/`fn`/`impl`/`trait`) is
//! parsed with the same functions `Suppressions` uses for the per-file
//! rules (`utils::allowance::directives_for_line`,
//! `utils::attributes::parse_arch_lint_allow_attr`) and recorded on the
//! [`EdgeSite`] as an [`AllowDirective`] tagged with a
//! [`DirectiveSource`](crate::declarative::graph::DirectiveSource) (rule
//! names normalized to `snake_case` by `EdgeSite::with_allow_directive`
//! itself). A rule built on the graph (currently
//! [`AcyclicRule`](super::AcyclicRule), `ALD009`) decides for itself which
//! directives name it ([`EdgeSite::allow_directive`]) and drops a site
//! accordingly before computing anything — the source lets it tell an
//! attribute (never needs a `reason`) from a comment (does, on an
//! error-severity rule) apart.

use syn::spanned::Spanned;

use super::allow_scope::ItemScope;
use super::binding_walk::{walk_file, PathSink, WalkCtx};
use super::expand_use_tree;
use super::scope_dep::{resolve_inline_target, resolve_relative_target_scopes, use_target};
use crate::context::FileContext;
use crate::declarative::graph::{DirectiveSource, EdgeKind, EdgeSite, ScopeGraph};
use crate::declarative::model::{DeclarativeConfig, ScopeName};
use crate::packages::PathOrigin;
use crate::types::Location;
use crate::utils::allowance::{directives_for_line, AllowDirective};
use crate::utils::attributes::parse_arch_lint_allow_attr;

/// Visitor that records scope-crossing references of one file.
pub(crate) struct ScopeEdgeCollector<'a> {
    ctx: &'a FileContext<'a>,
    /// Where the paths of the file start from (`ctx.path_origin()`, made once).
    origin: PathOrigin<'a>,
    config: &'a DeclarativeConfig,
    file_scopes: Vec<&'a ScopeName>,
    graph: &'a mut ScopeGraph,
    /// `#[arch_lint::allow(...)]` directives of every enclosing `mod` / `fn` /
    /// `impl` / `trait` (the items [`ItemScope::of`] answers for, a `mod foo;`
    /// included), outermost first; one entry per enclosing scope (possibly
    /// empty). Flattened onto a site's own directives in
    /// [`ScopeEdgeCollector::site_directives`].
    scope_directives: Vec<Vec<AllowDirective>>,
}

impl<'a> ScopeEdgeCollector<'a> {
    /// Records every scope-crossing reference in `ast` into `graph`.
    ///
    /// A file that belongs to no declared scope contributes nothing.
    pub(crate) fn collect(
        config: &'a DeclarativeConfig,
        ctx: &'a FileContext<'a>,
        ast: &syn::File,
        graph: &'a mut ScopeGraph,
    ) {
        let file_scopes = config.scopes_for_path(&ctx.relative_path);
        if file_scopes.is_empty() {
            return;
        }

        let mut collector = Self {
            ctx,
            origin: ctx.path_origin(),
            config,
            file_scopes,
            graph,
            scope_directives: Vec::new(),
        };
        walk_file(ast, ctx.crate_module(), &mut collector);
    }

    /// The scopes a site for a reference *to* `to` is recorded *from*: the
    /// scopes of this file that the graph admits an edge to `to` from
    /// ([`ScopeGraph::admits`]). A file can belong to several scopes, so this
    /// is not the same as `to` not being one of them.
    ///
    /// This is the one place that says from where a site is recorded: both
    /// [`ScopeEdgeCollector::record`] and the question whether a `use` line
    /// already recorded a site for a scope are answered by it.
    fn sources_for<'s>(&'s self, to: &'s ScopeName) -> impl Iterator<Item = &'a ScopeName> + 's {
        self.file_scopes
            .iter()
            .copied()
            .filter(move |from| ScopeGraph::admits(from, to))
    }

    /// Pushes one enclosing scope's `#[arch_lint::allow(...)]` directives
    /// onto the stack; pair with [`ScopeEdgeCollector::pop_scope`].
    fn push_scope(&mut self, attrs: &[syn::Attribute]) {
        self.scope_directives.push(directives_from_attrs(attrs));
    }

    fn pop_scope(&mut self) {
        self.scope_directives.pop();
    }

    /// Every directive in scope at a site: enclosing `mod`/`fn`/`impl`/
    /// `trait` attributes (outermost first), then the site's own item
    /// attributes (a `use` item; `None` for an inline path, which has no
    /// item of its own), then the inline comment directive(s) on `span`'s
    /// line. This order matches the priority `Suppressions` gives the three
    /// mechanisms for the per-file rules — enclosing scope and item
    /// attributes (no reason required) before the inline comment (reason
    /// required for an error-severity rule).
    fn site_directives(
        &self,
        span: proc_macro2::Span,
        attrs: Option<&[syn::Attribute]>,
    ) -> Vec<(DirectiveSource, AllowDirective)> {
        let mut directives: Vec<(DirectiveSource, AllowDirective)> = self
            .scope_directives
            .iter()
            .flatten()
            .cloned()
            .map(|d| (DirectiveSource::Scope, d))
            .collect();
        if let Some(attrs) = attrs {
            directives.extend(
                directives_from_attrs(attrs)
                    .into_iter()
                    .map(|d| (DirectiveSource::Item, d)),
            );
        }
        directives.extend(
            comment_directives_at(self.ctx.content, span.start().line)
                .into_iter()
                .map(|d| (DirectiveSource::Comment, d)),
        );
        directives
    }

    /// Records one site per (source scope, target scope) pair for a reference
    /// written as `path` that reaches `targets`.
    fn record(
        &mut self,
        targets: &[&ScopeName],
        path: &str,
        span: proc_macro2::Span,
        kind: EdgeKind,
        attrs: Option<&[syn::Attribute]>,
    ) {
        if targets.is_empty() {
            return;
        }

        let directives = self.site_directives(span, attrs);

        for &to in targets {
            // Collected first: `sources_for` borrows `self`, and `add_edge`
            // below needs `self.graph` mutably.
            let sources: Vec<&ScopeName> = self.sources_for(to).collect();
            for from in sources {
                let mut site = EdgeSite::new(
                    Location::from_span(self.ctx.relative_path.clone(), span),
                    kind,
                    path,
                );
                for (source, directive) in &directives {
                    site = site.with_allow_directive(*source, directive.clone());
                }
                self.graph.add_edge(from.clone(), to.clone(), site);
            }
        }
    }
}

/// Parses every `#[arch_lint::allow(...)]` attribute of `attrs`.
///
/// Rule names are normalized to `snake_case` by
/// [`EdgeSite::with_allow_directive`](crate::declarative::graph::EdgeSite::with_allow_directive)
/// itself when the directive is recorded, not here.
fn directives_from_attrs(attrs: &[syn::Attribute]) -> Vec<AllowDirective> {
    attrs
        .iter()
        .filter_map(parse_arch_lint_allow_attr)
        .collect()
}

/// Parses the `// arch-lint: allow(...)` comment directive(s) on `line` or
/// the comment-only line above it, via the one shared lookup
/// [`check_allow_with_reason`](crate::utils::allowance::check_allow_with_reason)
/// also uses, so the two cannot drift apart.
fn comment_directives_at(content: &str, line: usize) -> Vec<AllowDirective> {
    directives_for_line(content, line)
}

impl PathSink for ScopeEdgeCollector<'_> {
    fn enter_item(&mut self, item: &ItemScope<'_>) {
        self.push_scope(item.attrs());
    }

    fn exit_item(&mut self, _item: &ItemScope<'_>) {
        self.pop_scope();
    }

    fn use_item(&mut self, node: &syn::ItemUse, at: &WalkCtx<'_>) {
        for use_item in expand_use_tree(&node.tree, "") {
            let targets = resolve_relative_target_scopes(
                self.config,
                self.origin,
                at.module(),
                use_target(node, &use_item, at),
            );
            self.record(
                &targets,
                &use_item.path,
                use_item.span,
                EdgeKind::Use,
                Some(&node.attrs),
            );
        }
    }

    fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>) {
        // `use` items hold `UseTree`s, not `syn::Path`, so a `use` is never
        // recorded twice here.
        let Some(target) = resolve_inline_target(self.config, self.origin, node, at) else {
            return;
        };
        // The `use` line has settled a name when it recorded a site for a
        // scope it reached; the graph has no rule to carry an allow on it to
        // where the name is used, so nothing more is recorded for that name.
        let targets = target.undecided(|scope| self.sources_for(scope).next().is_some());
        self.record(
            targets,
            target.written(),
            node.span(),
            EdgeKind::Inline,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        app_packages, link_packages, make_ctx, make_ctx_in, package_manifest, parse_file,
        INFRA_DEPENDENCY,
    };
    use super::*;
    use crate::declarative::model::{GlobPattern, Scope};

    fn name(s: &str) -> ScopeName {
        ScopeName::new(s).expect("valid scope name")
    }

    fn config() -> DeclarativeConfig {
        let scopes = vec![
            Scope::new(
                name("domain"),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                name("infra"),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
            Scope::new(name("app"), vec![GlobPattern::new("src/app/**").unwrap()]),
        ];
        DeclarativeConfig::new(scopes, vec![], vec![], vec![]).expect("valid config")
    }

    fn collect(path: &str, code: &str) -> ScopeGraph {
        let config = config();
        let ctx = make_ctx(path, code);
        let ast = parse_file(code);
        let mut graph = ScopeGraph::new();
        ScopeEdgeCollector::collect(&config, &ctx, &ast, &mut graph);
        graph
    }

    #[test]
    fn use_item_records_an_edge_at_the_leaf_identifier() {
        let code = "use crate::infra::db::Pool;\n\npub fn f() {}\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(sites[0].path, "crate::infra::db::Pool");
        assert_eq!(sites[0].location.line, 1);
        assert_eq!(sites[0].location.column, 23, "column of `Pool`");
        assert_eq!(
            sites[0].location.file,
            std::path::PathBuf::from("src/domain/service.rs")
        );
    }

    #[test]
    fn grouped_use_records_one_site_per_leaf() {
        let code = "use crate::infra::{db::Pool, cache::Redis};\n";
        let graph = collect("src/domain/service.rs", code);
        assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 2);
    }

    #[test]
    fn inline_path_records_an_inline_edge() {
        let code = "pub fn f() { crate::infra::db::connect(); }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "crate::infra::db::connect");
    }

    #[test]
    fn same_scope_reference_is_not_an_edge() {
        let code = "use crate::domain::entity::User;\n";
        let graph = collect("src/domain/service.rs", code);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn external_crate_and_bare_paths_are_not_edges() {
        // `tokio::sync::Mutex` is an external crate; `bare::path` has no
        // `crate::`/`self::`/`super::` prefix (and isn't `pub use` chased).
        // Neither is resolved to a scope at all.
        let code = "use tokio::sync::Mutex;\nuse bare::path;\n";
        let graph = collect("src/domain/service.rs", code);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn single_super_from_domain_service_stays_in_domain_scope() {
        // `self::x::Y` and one `super::infra::db::Pool` from
        // `crate::domain::service` both resolve into `domain` (`self::` to
        // `crate::domain::service::x::Y`; one `super::` to
        // `crate::domain::infra::db::Pool` — still under `src/domain/**`).
        // They are resolved, but a same-scope reference is not an edge.
        let code = "use super::infra::db::Pool;\nuse self::x::Y;\n";
        let graph = collect("src/domain/service.rs", code);
        assert_eq!(graph.edge_count(), 0);
    }

    /// Acceptance 3 (first case): `use super::super::infra::db::Pool;` in
    /// `src/domain/service.rs` is the same reference as acceptance 1 and
    /// produces the matching `domain -> infra` `Use` edge.
    #[test]
    fn double_super_use_item_records_domain_to_infra_edge() {
        let code = "use super::super::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(sites[0].path, "super::super::infra::db::Pool");
    }

    /// Acceptance 3 (second case): `use self::helpers::f;` in
    /// `src/domain/mod.rs` resolves to `domain` (same as the file's own
    /// scope), so it produces no edge.
    #[test]
    fn self_use_item_in_domain_mod_rs_produces_no_edge() {
        let code = "use self::helpers::f;\n";
        let graph = collect("src/domain/mod.rs", code);
        assert_eq!(graph.edge_count(), 0);
    }

    #[test]
    fn inline_double_super_path_records_an_inline_edge() {
        let code = "pub fn f() { super::super::infra::db::connect(); }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "super::super::infra::db::connect");
    }

    #[test]
    fn super_climbs_relative_to_inline_mod() {
        // Mirrors `scope_dep_super_climbs_relative_to_inline_mod`: three
        // `super`s are needed to reach the crate root from inside the
        // inline `wiring` module.
        let code = "mod wiring {\n    use super::super::super::infra::db::Pool;\n}\n";
        let graph = collect("src/domain/service.rs", code);

        assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 1);
    }

    /// A bodyless `mod helpers;` must not push onto the mod stack; a
    /// following sibling `use` at file level still resolves against the
    /// file's own module (mirrors `scope_dep`'s test of the same name).
    #[test]
    fn bodyless_mod_declaration_does_not_affect_following_use_edge() {
        let code = "mod helpers;\nuse super::super::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);
        assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 1);
    }

    /// A `super::` that would climb above the crate root produces no edge.
    #[test]
    fn super_above_crate_root_produces_no_edge() {
        let config = DeclarativeConfig::new(
            vec![
                Scope::new(name("root"), vec![GlobPattern::new("src/*.rs").unwrap()]),
                Scope::new(
                    name("infra"),
                    vec![GlobPattern::new("src/infra/**").unwrap()],
                ),
            ],
            vec![],
            vec![],
            vec![],
        )
        .expect("valid config");
        let code = "use super::infra::db::Pool;\n";
        let ctx = make_ctx("src/lib.rs", code);
        let ast = parse_file(code);
        let mut graph = ScopeGraph::new();
        ScopeEdgeCollector::collect(&config, &ctx, &ast, &mut graph);

        assert!(graph.is_empty(), "{graph:#?}");
    }

    #[test]
    fn file_outside_every_scope_contributes_nothing() {
        let code = "use crate::infra::db::Pool;\n";
        let graph = collect("src/other/thing.rs", code);
        assert!(graph.is_empty());
    }

    #[test]
    fn reverse_direction_is_a_distinct_edge() {
        let mut graph = collect("src/domain/service.rs", "use crate::infra::db::Pool;\n");
        let config = config();
        let code = "use crate::domain::entity::User;\n";
        let ctx = make_ctx("src/infra/db.rs", code);
        ScopeEdgeCollector::collect(&config, &ctx, &parse_file(code), &mut graph);

        assert!(graph.has_edge(&name("domain"), &name("infra")));
        assert!(graph.has_edge(&name("infra"), &name("domain")));
        assert_eq!(graph.edge_count(), 2);
    }

    // ── `allow` directives are recorded onto the site ──

    #[test]
    fn comment_allow_acyclic_is_recorded_on_the_site() {
        let code =
            "// arch-lint: allow(acyclic) reason=\"bootstrap\"\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert!(sites[0].allow_directive("acyclic").is_some());
        assert_eq!(
            sites[0]
                .allow_directive("acyclic")
                .and_then(|(_, d)| d.reason.as_deref()),
            Some("bootstrap")
        );
    }

    /// Acceptance 5 (trailing-allow-comment fix): a comment placed after
    /// the `use` on the same line is recorded on the site exactly as a
    /// leading comment is, with `DirectiveSource::Comment`.
    #[test]
    fn trailing_comment_allow_is_recorded_on_the_site_as_a_comment_source() {
        let code =
            "use crate::infra::db::Pool; // arch-lint: allow(acyclic) reason=\"bootstrap\"\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        let (source, directive) = sites[0].allow_directive("acyclic").expect("recorded");
        assert_eq!(source, DirectiveSource::Comment);
        assert_eq!(directive.reason.as_deref(), Some("bootstrap"));
    }

    /// A trailing comment is scoped to its own line: it must not also be
    /// recorded on the following line's site — only a comment-only line
    /// above a site supplies it a directive.
    #[test]
    fn trailing_comment_on_one_use_is_not_recorded_on_the_next_use_site() {
        let code = "use crate::infra::db::Pool; // arch-lint: allow(acyclic) reason=\"bootstrap\"\nuse crate::infra::cache::Redis;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 2, "{sites:#?}");
        assert!(
            sites[0].allow_directive("acyclic").is_some(),
            "the trailing directive's own line should carry it: {sites:#?}"
        );
        assert!(
            sites[1].allow_directive("acyclic").is_none(),
            "the next line must not inherit the trailing directive: {sites:#?}"
        );
    }

    #[test]
    fn comment_allow_without_reason_is_still_recorded_with_no_reason() {
        let code = "// arch-lint: allow(acyclic)\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        let (_, directive) = sites[0].allow_directive("acyclic").expect("recorded");
        assert!(directive.reason.is_none());
    }

    #[test]
    fn attribute_allow_acyclic_on_a_use_item_is_recorded() {
        let code =
            "#[arch_lint::allow(acyclic, reason = \"bootstrap\")]\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert!(sites[0].allow_directive("acyclic").is_some());
    }

    #[test]
    fn allow_by_code_is_recorded_as_the_code_spelling() {
        let code = "// arch-lint: allow(ALD009) reason=\"x\"\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert!(sites[0].allow_directive("ALD009").is_some());
        // Same directive, looked up by the kind name: `allow_directive`
        // matches by rule name, not by which spelling was used to find it,
        // so a directive naming the code also answers to the kind name
        // only if the code and the kind name are themselves the same
        // string after normalization — they are not, so this one does not
        // match "acyclic".
        assert!(sites[0].allow_directive("acyclic").is_none());
    }

    #[test]
    fn user_name_allow_is_recorded_normalized_regardless_of_comment_spelling() {
        // B2: `name = "no_cycles"` (snake_case in the TOML) is still honored
        // by a kebab-case comment, and vice versa.
        let kebab_comment =
            "// arch-lint: allow(no-cycles) reason=\"x\"\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", kebab_comment);
        let sites = graph.sites(&name("domain"), &name("infra"));
        assert!(sites[0].allow_directive("no_cycles").is_some());
        assert!(sites[0].allow_directive("no-cycles").is_some());

        let snake_comment =
            "// arch-lint: allow(no_cycles) reason=\"x\"\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", snake_comment);
        let sites = graph.sites(&name("domain"), &name("infra"));
        assert!(sites[0].allow_directive("no-cycles").is_some());
    }

    #[test]
    fn unrelated_use_item_has_no_allow_directives() {
        let code = "use crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert!(sites[0].allow_directives().is_empty());
    }

    #[test]
    fn inline_path_honors_comment_allow_too() {
        let code =
            "// arch-lint: allow(acyclic) reason=\"x\"\npub fn f() { crate::infra::db::connect(); }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert!(sites[0].allow_directive("acyclic").is_some());
    }

    // ── S5: outer-scope attribute allows apply to sites inside them ──

    #[test]
    fn fn_level_attribute_suppresses_an_inline_path_site() {
        let code = "#[arch_lint::allow(acyclic, reason = \"x\")]\npub fn f() { crate::infra::db::connect(); }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert!(sites[0].allow_directive("acyclic").is_some());
    }

    /// Acceptance 4 (kebab-attribute-allow): a kebab-case
    /// `#[arch_lint::allow(...)]` attribute on an enclosing `fn` is
    /// recorded on the inline-path site it covers, tagged
    /// `DirectiveSource::Scope` — the same source an enclosing `mod`'s
    /// attribute gets (see `mod_level_attribute_suppresses_a_use_inside_the_inline_mod`,
    /// below). Before the fix, `directives_from_attrs` (via
    /// `parse_arch_lint_allow_attr`) never produced a rule name matching
    /// `no-cycles` in attribute form at all, so nothing was ever recorded
    /// for it here.
    #[test]
    fn fn_level_kebab_case_attribute_is_recorded_as_a_scope_source() {
        let code =
            "#[arch_lint::allow(no-cycles, reason = \"x\")]\npub fn f() { crate::infra::db::connect(); }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        let (source, directive) = sites[0].allow_directive("no-cycles").expect("recorded");
        assert_eq!(source, DirectiveSource::Scope);
        assert_eq!(directive.reason.as_deref(), Some("x"));
    }

    #[test]
    fn mod_level_attribute_suppresses_a_use_inside_the_inline_mod() {
        let code = "#[arch_lint::allow(acyclic, reason = \"x\")]\nmod wiring {\n    use crate::infra::db::Pool;\n}\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1);
        assert!(sites[0].allow_directive("acyclic").is_some());
    }

    #[test]
    fn a_sibling_outside_the_allowed_mod_is_not_suppressed() {
        let code = "#[arch_lint::allow(acyclic, reason = \"x\")]\nmod wiring {\n    use crate::infra::db::Pool;\n}\nuse crate::infra::cache::Redis;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 2);
        let suppressed: Vec<bool> = sites
            .iter()
            .map(|s| s.allow_directive("acyclic").is_some())
            .collect();
        assert_eq!(suppressed, [true, false], "{sites:#?}");
    }

    // ── inline paths through the names a `use` binds ──

    fn scope(scope_name: &str, globs: &[&str]) -> Scope {
        Scope::new(
            name(scope_name),
            globs.iter().map(|g| GlobPattern::new(g).unwrap()).collect(),
        )
    }

    fn collect_in(scopes: Vec<Scope>, path: &str, code: &str) -> ScopeGraph {
        let config = DeclarativeConfig::new(scopes, vec![], vec![], vec![]).expect("valid config");
        let ctx = make_ctx(path, code);
        let ast = parse_file(code);
        let mut graph = ScopeGraph::new();
        ScopeEdgeCollector::collect(&config, &ctx, &ast, &mut graph);
        graph
    }

    /// `infra-db` is narrower than the module `infra` that files import.
    fn narrow_scopes() -> Vec<Scope> {
        vec![
            scope("domain", &["src/domain/**"]),
            scope("infra-db", &["src/infra/db/**"]),
        ]
    }

    const IMPORT_THEN_CALL: &str = "use crate::infra;\nfn f() { infra::db::connect(); }";

    /// (a) The `use` line reaches no scope, so the inline path is the only
    /// reference the graph can see.
    #[test]
    fn inline_path_through_an_imported_module_records_a_site_for_a_narrower_scope() {
        let graph = collect_in(narrow_scopes(), "src/domain/service.rs", IMPORT_THEN_CALL);

        let sites = graph.sites(&name("domain"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "infra::db::connect", "the path as written");
        assert_eq!(sites[0].location.line, 2);
    }

    /// (d) When the `use` line reaches a scope and records a site for it, the
    /// name used after it adds none.
    #[test]
    fn use_line_that_recorded_a_site_leaves_the_name_alone_where_it_is_used() {
        let graph = collect("src/domain/service.rs", IMPORT_THEN_CALL);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(graph.edge_count(), 1);
    }

    /// (k) The `use` line recorded a site for `infra`, so the inline path into
    /// `infra-db` records none, although `infra-db` is a different scope.
    #[test]
    fn use_line_site_also_covers_a_different_scope_reached_through_the_name() {
        let scopes = vec![
            scope("domain", &["src/domain/**"]),
            scope("infra", &["src/infra/mod.rs"]),
            scope("infra-db", &["src/infra/db/**"]),
        ];
        let graph = collect_in(scopes, "src/domain/service.rs", IMPORT_THEN_CALL);

        assert_eq!(graph.sites(&name("domain"), &name("infra")).len(), 1);
        assert!(
            graph.sites(&name("domain"), &name("infra-db")).is_empty(),
            "{graph:#?}"
        );
    }

    /// (o) A file importing a module of its own scope: the `use` line records
    /// nothing (an edge to its own scope is not one), so it has decided
    /// nothing and the inline path into `infra-db` is recorded.
    #[test]
    fn import_of_the_files_own_scope_does_not_hide_the_inline_path() {
        let scopes = vec![
            scope("infra", &["src/infra/*.rs"]),
            scope("infra-db", &["src/infra/db/**"]),
        ];
        let graph = collect_in(scopes, "src/infra/cache.rs", IMPORT_THEN_CALL);

        let sites = graph.sites(&name("infra"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(graph.edge_count(), 1, "{graph:#?}");
    }

    /// (q) A file that belongs to two scopes (`app` and `infra`) imports a
    /// module that is `app`. The `use` line records `infra → app`, because
    /// `infra` is a scope of the file that is not `app`; so the name is
    /// settled and nothing is added where it is used, for any pair.
    #[test]
    fn file_in_two_scopes_records_the_use_line_site_only() {
        let scopes = vec![
            scope("app", &["src/**"]),
            scope("infra", &["src/infra/*.rs"]),
            scope("infra-db", &["src/infra/db/**"]),
        ];
        let graph = collect_in(scopes, "src/infra/cache.rs", IMPORT_THEN_CALL);

        let use_sites = graph.sites(&name("infra"), &name("app"));
        assert_eq!(use_sites.len(), 1, "{graph:#?}");
        assert_eq!(use_sites[0].kind, EdgeKind::Use);
        assert!(graph.sites(&name("infra"), &name("infra-db")).is_empty());
        assert!(graph.sites(&name("app"), &name("infra-db")).is_empty());
        assert!(graph.sites(&name("app"), &name("infra")).is_empty());
        assert_eq!(graph.edge_count(), 1, "{graph:#?}");
    }

    /// (r) `Self` is bound to the self type of the `impl`, which is itself an
    /// inline path: one site, at the `impl`; `Self::connect()` adds none.
    #[test]
    fn self_of_an_impl_adds_no_site_beyond_the_impl_line() {
        let code =
            "use crate::infra;\nimpl infra::db::Pool {\n    fn f() { Self::connect(); }\n}\n";
        let graph = collect_in(narrow_scopes(), "src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "infra::db::Pool");
        assert_eq!(sites[0].location.line, 2);
    }

    /// (r2) A one-segment self type is not an inline path: the `use` line is
    /// the one site, and neither the `impl` line nor `Self::connect()` adds
    /// any.
    #[test]
    fn self_of_an_impl_with_a_one_segment_type_adds_no_site_beyond_the_use_line() {
        let code = "use crate::infra::db::Pool;\nimpl Pool {\n    fn f() { Self::connect(); }\n}\n";
        let graph = collect_in(narrow_scopes(), "src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(sites[0].location.line, 1);
    }

    // ── names a nested `mod` takes from its parent ──

    /// A nested `mod` takes `infra` from its parent with `use super::`.
    const NESTED_USE_SUPER: &str = "use crate::infra;\nmod m {\n    use super::infra;\n    fn f() { infra::db::connect(); }\n}";

    /// (C1) The glob form: the parent's `use` line reaches no scope, so the
    /// name used in the nested `mod` is the one site, recorded as written.
    #[test]
    fn name_a_nested_mod_takes_with_a_super_glob_records_an_inline_site() {
        let code = "use crate::infra;\nmod tests {\n    use super::*;\n    fn f() { infra::db::connect(); }\n}\n";
        let graph = collect_in(narrow_scopes(), "src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "infra::db::connect", "the path as written");
        assert_eq!(sites[0].location.line, 4);
    }

    /// (C2) The parent's `use` line recorded a site, so the nested `mod` adds
    /// none for the name it took from it.
    #[test]
    fn use_line_that_recorded_a_site_leaves_the_name_a_nested_mod_took_alone() {
        let graph = collect("src/domain/service.rs", NESTED_USE_SUPER);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(sites[0].location.line, 1);
        assert_eq!(graph.edge_count(), 1);
    }

    /// (C3) A file in two scopes: the parent's `use` line recorded `infra →
    /// app`, which settles the name for the nested `mod` too.
    #[test]
    fn file_in_two_scopes_records_no_site_for_the_nested_mod() {
        let scopes = vec![
            scope("app", &["src/**"]),
            scope("infra", &["src/infra/*.rs"]),
            scope("infra-db", &["src/infra/db/**"]),
        ];
        let graph = collect_in(scopes, "src/infra/cache.rs", NESTED_USE_SUPER);

        assert!(graph.sites(&name("infra"), &name("infra-db")).is_empty());
        assert!(graph.sites(&name("app"), &name("infra-db")).is_empty());
    }

    /// (C4) The nested `mod` takes `helpers` from a parent that took it with
    /// `use super::` too: the module is `crate::domain::helpers`, not a
    /// `helpers` under the parent, so no site is recorded for the narrower
    /// scope.
    #[test]
    fn use_super_of_a_name_the_parent_took_with_use_super_records_no_wrong_site() {
        let code = "use super::helpers;\nmod m {\n    use super::helpers;\n    fn f() { helpers::x(); }\n}\n";
        let scopes = vec![
            scope("domain", &["src/domain/**"]),
            scope("sh", &["src/domain/service/helpers/x*"]),
        ];
        let graph = collect_in(scopes, "src/domain/service.rs", code);

        assert!(graph.sites(&name("domain"), &name("sh")).is_empty());
    }

    /// (C5) An item of the parent is the relative path to it, so the site is
    /// recorded as before.
    #[test]
    fn parents_mod_taken_with_use_super_records_an_inline_site() {
        let code = "pub mod infra;\nmod wiring {\n    use super::infra;\n    fn f() { infra::db::connect(); }\n}\n";
        let scopes = vec![
            scope("root", &["src/lib.rs"]),
            scope("infra-db", &["src/infra/db/**"]),
        ];
        let graph = collect_in(scopes, "src/lib.rs", code);

        let sites = graph.sites(&name("root"), &name("infra-db"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "infra::db::connect", "the path as written");
    }

    /// (n3) An allow on a `trait` is recorded on the sites inside it as a
    /// `Scope` directive, as it always was.
    #[test]
    fn allow_on_a_trait_is_recorded_as_a_scope_directive() {
        let code = "#[arch_lint::allow(acyclic, reason = \"x\")]\ntrait T { fn f() { crate::infra::db::connect(); } }\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        let (source, directive) = sites[0].allow_directive("acyclic").expect("recorded");
        assert_eq!(source, DirectiveSource::Scope);
        assert_eq!(directive.reason.as_deref(), Some("x"));
    }

    /// (n4) An allow on a `mod foo;` covers only the declaration's own
    /// attributes, so it does not reach a site that follows the declaration.
    #[test]
    fn allow_on_a_bodyless_mod_does_not_reach_the_following_site() {
        let code =
            "#[arch_lint::allow(acyclic, reason = \"x\")]\nmod foo;\nuse crate::infra::db::Pool;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert!(sites[0].allow_directive("acyclic").is_none(), "{sites:#?}");
    }

    /// (n5) The same allow does cover a path in the declaration's own
    /// attributes, as it does for the per-file rules, and stops at the
    /// declaration: the `use` after it records no directive.
    #[test]
    fn allow_on_a_bodyless_mod_covers_a_path_in_its_own_attributes() {
        let code = "#[arch_lint::allow(acyclic, reason = \"x\")]\n#[crate::infra::db::marker]\nmod foo;\nuse crate::infra::cache::Redis;\n";
        let graph = collect("src/domain/service.rs", code);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 2, "{sites:#?}");
        assert_eq!(sites[0].path, "crate::infra::db::marker");
        let (source, directive) = sites[0].allow_directive("acyclic").expect("recorded");
        assert_eq!(source, DirectiveSource::Scope);
        assert_eq!(directive.reason.as_deref(), Some("x"));
        assert!(sites[1].allow_directive("acyclic").is_none(), "{sites:#?}");
    }

    // ── references to other packages of the project ──

    /// The graph of `code` in a file of `app-domain`, which depends on
    /// `app-infra`; `domain` is all of `app-domain` and `infra` all of
    /// `app-infra`'s `src/`.
    fn collect_dependent(code: &str) -> ScopeGraph {
        let config = DeclarativeConfig::new(
            vec![
                scope("domain", &["crates/app-domain/**"]),
                scope("infra", &["crates/app-infra/src/**"]),
            ],
            vec![],
            vec![],
            vec![],
        )
        .expect("valid config");
        let packages = app_packages(INFRA_DEPENDENCY);
        let path = "crates/app-domain/src/service.rs";
        let ctx = make_ctx_in(&packages, path, code);
        let ast = parse_file(code);
        let mut graph = ScopeGraph::new();
        ScopeEdgeCollector::collect(&config, &ctx, &ast, &mut graph);
        graph
    }

    /// The `crate::` path of a file of a library in `lib/` is a path of that
    /// directory, so the graph records the reference between its scopes.
    #[test]
    fn site_is_recorded_under_lib_path() {
        let config = DeclarativeConfig::new(
            vec![
                scope("domain", &["crates/app/lib/domain/**"]),
                scope("infra", &["crates/app/lib/infra/**"]),
            ],
            vec![],
            vec![],
            vec![],
        )
        .expect("valid config");
        let app = package_manifest("app", "\n[lib]\npath = \"lib/lib.rs\"\n");
        let packages = link_packages(&[("crates/app", app.as_str())]);
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx_in(&packages, "crates/app/lib/domain/mod.rs", code);
        let ast = parse_file(code);
        let mut graph = ScopeGraph::new();
        ScopeEdgeCollector::collect(&config, &ctx, &ast, &mut graph);

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].path, "crate::infra::db::Pool");
    }

    #[test]
    fn use_of_another_package_records_a_use_site() {
        let graph = collect_dependent("use app_infra::db::Pool;");

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Use);
        assert_eq!(sites[0].path, "app_infra::db::Pool");
    }

    #[test]
    fn inline_path_of_another_package_records_an_inline_site() {
        let graph = collect_dependent("fn f() { app_infra::db::connect(); }");

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Inline);
        assert_eq!(sites[0].path, "app_infra::db::connect");
    }

    /// The `use` line recorded the site; the name used after it adds
    /// none.
    #[test]
    fn name_a_use_binds_to_another_package_adds_no_second_site() {
        let graph = collect_dependent("use app_infra::db;\nfn f() { db::connect(); }");

        let sites = graph.sites(&name("domain"), &name("infra"));
        assert_eq!(sites.len(), 1, "{sites:#?}");
        assert_eq!(sites[0].kind, EdgeKind::Use);
    }

    /// A name of the file, a glob of its own modules, a glob of a module of
    /// the file, and a `mod` under a `cfg` all hide the package.
    #[test]
    fn what_hides_the_package_records_no_site() {
        for code in [
            "#[cfg(unix)]\nmod app_infra;\nfn f() { app_infra::db::connect(); }",
            "mod app_infra;\nmod tests {\n    use super::*;\n    fn t() { app_infra::db::connect(); }\n}",
            "use crate::helpers::*;\nfn f() { app_infra::db::connect(); }",
            "mod helpers;\nuse helpers::*;\nfn f() { app_infra::db::connect(); }",
        ] {
            let graph = collect_dependent(code);
            assert!(
                graph.sites(&name("domain"), &name("infra")).is_empty(),
                "{code}"
            );
        }
    }
}
