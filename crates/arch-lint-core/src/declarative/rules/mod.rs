//! Declarative rule implementations (syn visitors), plus [`AcyclicRule`]
//! (`ALD009`), [`IndependentRule`] (`ALD010`) and [`AllowDepRule`]
//! (`ALD011`), the three project-wide [`ProjectRule`](crate::rule::ProjectRule)s
//! in this module: each runs on the
//! [`ScopeGraph`](crate::declarative::graph::ScopeGraph) collected while the
//! per-file rules run, rather than on one file's `syn` AST.
//!
//! Converts domain model rules into [`Rule`](crate::rule::Rule) trait
//! implementations that analyze `syn` ASTs. One submodule per rule kind; this
//! module holds the re-exports and the helpers shared by two or more of them.
//! Analysis parts a rule is built on live beside them: `use_bindings` resolves
//! the names a file's `use` declarations bring into scope, `binding_walk`
//! walks a file for the rules that read paths against those names, and
//! `allow_scope` decides which items open an `#[arch_lint::allow(..)]` scope
//! for all of them.

use quote::ToTokens;
use syn::spanned::Spanned;

use crate::context::FileContext;
use crate::declarative::model::{ItemKind, TypePosition};
use crate::types::{Location, Severity, Violation};

mod acyclic;
mod allow_dep;
mod allow_scope;
mod binding_walk;
mod collect;
mod deny_attr;
mod deny_call;
mod deny_return;
mod deny_type;
mod graph_suppress;
mod independent;
mod layering;
mod naming;
mod require_attr;
mod require_return;
mod require_use;
mod restrict_use;
mod scope_dep;
mod suppress;
mod use_bindings;

use allow_scope::ItemScope;

pub(crate) use collect::ScopeEdgeCollector;
pub(crate) use suppress::{missing_reason_violation, Decision, Suppressions};

pub use acyclic::AcyclicRule;
pub use allow_dep::AllowDepRule;
pub use deny_attr::DenyAttrRule;
pub use deny_call::DenyCallRule;
pub use deny_return::DenyReturnRule;
pub use deny_type::DenyTypeRule;
pub use independent::IndependentRule;
pub use layering::LayeringRule;
pub use naming::NamingRule;
pub use require_attr::RequireAttrRule;
pub use require_return::RequireReturnRule;
pub use require_use::RequireUseRule;
pub use restrict_use::RestrictUseRule;
pub use scope_dep::ScopeDepRule;

// ────────────────────────────────────────────
// UseTree expansion
// ────────────────────────────────────────────

/// A resolved use-path with its source span.
pub(crate) struct ResolvedUse {
    /// Full path like `sqlx::Pool` or `std::collections::HashMap`.
    pub(crate) path: String,
    /// Span of the leaf node for error reporting.
    pub(crate) span: proc_macro2::Span,
    /// The name this leaf brings into scope, if any (see [`UseBinding`]).
    pub(crate) binding: Option<UseBinding>,
}

/// A name a `use` leaf brings into scope: `use a::B as C;` binds `C` to `a::B`.
pub(crate) struct UseBinding {
    /// The name in scope.
    pub(crate) name: String,
    /// The path it stands for, as written in the `use`.
    pub(crate) target: String,
}

/// Recursively expands a [`syn::UseTree`] into flat `::` separated paths.
///
/// For example, `use std::collections::{HashMap, BTreeMap};` expands to
/// `["std::collections::HashMap", "std::collections::BTreeMap"]`.
///
/// Each leaf also carries the name it binds. A name binds itself
/// (`B` → `a::B`), a rename its alias (`C` → `a::B`, none for `as _`), and
/// `self` in a group the group's parent (`use a::{self}` binds `a` → `a`,
/// `{self as x}` binds `x` → `a`). A glob binds nothing. `path` is not
/// affected: `use a::{self}` is still `a::self`.
pub(crate) fn expand_use_tree(tree: &syn::UseTree, prefix: &str) -> Vec<ResolvedUse> {
    match tree {
        syn::UseTree::Path(p) => {
            let new_prefix = if prefix.is_empty() {
                p.ident.to_string()
            } else {
                format!("{prefix}::{}", p.ident)
            };
            expand_use_tree(&p.tree, &new_prefix)
        }
        syn::UseTree::Name(n) => {
            let path = if prefix.is_empty() {
                n.ident.to_string()
            } else {
                format!("{prefix}::{}", n.ident)
            };
            let binding = if n.ident == "self" {
                group_self_binding(prefix, None)
            } else {
                Some(UseBinding {
                    name: n.ident.to_string(),
                    target: path.clone(),
                })
            };
            vec![ResolvedUse {
                path,
                span: n.ident.span(),
                binding,
            }]
        }
        syn::UseTree::Rename(r) => {
            let path = if prefix.is_empty() {
                r.ident.to_string()
            } else {
                format!("{prefix}::{}", r.ident)
            };
            let binding = if r.rename == "_" {
                None
            } else if r.ident == "self" {
                group_self_binding(prefix, Some(r.rename.to_string()))
            } else {
                Some(UseBinding {
                    name: r.rename.to_string(),
                    target: path.clone(),
                })
            };
            vec![ResolvedUse {
                path,
                span: r.ident.span(),
                binding,
            }]
        }
        syn::UseTree::Glob(g) => {
            let path = if prefix.is_empty() {
                "*".to_string()
            } else {
                format!("{prefix}::*")
            };
            vec![ResolvedUse {
                path,
                span: g.span(),
                binding: None,
            }]
        }
        syn::UseTree::Group(g) => g
            .items
            .iter()
            .flat_map(|item| expand_use_tree(item, prefix))
            .collect(),
    }
}

/// The binding made by `self` inside a group: `use a::b::{self}` binds the
/// last segment of the parent (`b`) to the parent (`a::b`), or `alias` to it.
fn group_self_binding(parent: &str, alias: Option<String>) -> Option<UseBinding> {
    let name = alias.or_else(|| parent.rsplit("::").next().map(str::to_string))?;
    if parent.is_empty() || name.is_empty() {
        return None;
    }
    Some(UseBinding {
        name,
        target: parent.to_string(),
    })
}

/// Converts an inline qualified path (expression, type, trait bound, or
/// macro position — anywhere outside a `use` statement) to a flat
/// `::` separated string.
///
/// Returns `None` for single-segment paths (local names): they cannot denote
/// a cross-scope reference. Multi-segment paths are returned verbatim,
/// `self::` and `super::` included — resolving those relative to the
/// current module (`crate::`, `self::` and `super::` are followed; bare
/// paths and `pub use` re-exports are not) is the caller's job, done by
/// `scope_dep::resolve_relative_target_scopes`. Generic arguments are
/// dropped, so `crate::infra::Db::<T>` becomes `crate::infra::Db`; paths
/// nested inside generic arguments are visited separately by syn.
///
/// The string is the path as written. Resolving the name it starts with
/// through the file's `use` declarations is done by
/// `use_bindings::UseBindings`, which `restrict-use` reads directly and the
/// scope rules read through `scope_dep::resolve_inline_target`.
pub(crate) fn inline_path_to_string(path: &syn::Path) -> Option<String> {
    if path.segments.len() < 2 {
        return None;
    }
    Some(
        path.segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::"),
    )
}

/// Returns `true` for a `self::` / `super::` prefixed path (including the
/// bare `self` / `super`, which denotes the current / parent module itself).
///
/// Shared by `scope_dep` (which rewrites such a path to a `crate::` path) and
/// `use_bindings` (which lifts one to another module), so that both agree on
/// what counts as relative.
fn is_relative_path(path: &str) -> bool {
    path == "self" || path.starts_with("self::") || path == "super" || path.starts_with("super::")
}

// ────────────────────────────────────────────
// Item walking (shared by the item-level rules)
// ────────────────────────────────────────────

/// One item seen by the attribute / naming / return-type / type rules.
pub(crate) struct ItemView<'ast> {
    /// What kind of item this is.
    pub(crate) kind: ItemKind,
    /// Display name (identifier, or the rendered self type of an `impl`).
    pub(crate) name: String,
    /// The identifier, when the item has one.
    pub(crate) ident: Option<&'ast syn::Ident>,
    /// Span used for reporting (the identifier where there is one).
    pub(crate) span: proc_macro2::Span,
    /// Outer attributes on the item.
    pub(crate) attrs: &'ast [syn::Attribute],
    /// Whether the item is publicly reachable (see [`walk_items`]).
    pub(crate) is_pub: bool,
    /// The part of the item that declares types.
    pub(crate) shape: ItemShape<'ast>,
}

/// The part of an item that declares types.
#[derive(Clone, Copy)]
pub(crate) enum ItemShape<'ast> {
    /// A function: its signature.
    Fn(&'ast syn::Signature),
    /// A struct: its fields.
    Struct(&'ast syn::Fields),
    /// An enum: its variants.
    Enum(&'ast syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>),
    /// A union: its fields.
    Union(&'ast syn::FieldsNamed),
    /// Nothing the type rules read.
    Other,
}

/// A named, typed value an item declares: a field or a parameter.
pub(crate) struct TypedName<'ast> {
    /// Where it is declared.
    pub(crate) position: TypePosition,
    /// The enum variant it is a field of, if any.
    pub(crate) variant: Option<&'ast syn::Ident>,
    /// Its name.
    pub(crate) ident: &'ast syn::Ident,
    /// Its type, as written.
    pub(crate) ty: &'ast syn::Type,
}

impl<'ast> ItemView<'ast> {
    /// The signature, for functions.
    pub(crate) fn sig(&self) -> Option<&'ast syn::Signature> {
        match self.shape {
            ItemShape::Fn(sig) => Some(sig),
            _ => None,
        }
    }

    /// Every named field or parameter the item declares, in source order.
    ///
    /// This is the one place that decides what is a named, typed value: the
    /// named fields of a struct, a union and an enum variant, and the
    /// parameters of a function that are a plain name. A tuple struct's fields,
    /// `self` and a parameter that destructures a pattern have no name to
    /// match, so they are not listed.
    pub(crate) fn typed_names(&self) -> Vec<TypedName<'ast>> {
        let mut names = Vec::new();
        match self.shape {
            ItemShape::Fn(sig) => {
                for arg in &sig.inputs {
                    let syn::FnArg::Typed(typed) = arg else {
                        continue;
                    };
                    let syn::Pat::Ident(pat) = &*typed.pat else {
                        continue;
                    };
                    names.push(TypedName {
                        position: TypePosition::Param,
                        variant: None,
                        ident: &pat.ident,
                        ty: &typed.ty,
                    });
                }
            }
            ItemShape::Struct(fields) => push_fields(&mut names, fields.iter(), None),
            ItemShape::Union(fields) => push_fields(&mut names, fields.named.iter(), None),
            ItemShape::Enum(variants) => {
                for variant in variants {
                    push_fields(&mut names, variant.fields.iter(), Some(&variant.ident));
                }
            }
            ItemShape::Other => {}
        }
        names
    }
}

/// Pushes the named fields among `fields`; a field with no name is skipped.
fn push_fields<'ast>(
    names: &mut Vec<TypedName<'ast>>,
    fields: impl Iterator<Item = &'ast syn::Field>,
    variant: Option<&'ast syn::Ident>,
) {
    for field in fields {
        if let Some(ident) = &field.ident {
            names.push(TypedName {
                position: TypePosition::Field,
                variant,
                ident,
                ty: &field.ty,
            });
        }
    }
}

fn is_public(vis: &syn::Visibility) -> bool {
    matches!(vis, syn::Visibility::Public(_))
}

/// Walks module-level and impl-level items, calling `f` for each.
///
/// Function bodies are never entered, so items declared inside a `fn` are not
/// reported. Visibility is the item's own `pub` for free, module and inherent
/// impl items; items of a trait definition inherit the trait's visibility, and
/// items of a trait impl (and `impl` blocks themselves) count as public.
///
/// `scopes` tracks suppression while descending: every item that
/// [`ItemScope::of`] answers for widens it when it carries
/// `#[arch_lint::allow(...)]`, so `f` sees the enclosing scope of the item it is
/// called with. An item is emitted before its own scope is entered, so an allow
/// on `mod foo` suppresses both the `mod foo` item itself and everything inside
/// it. A `fn` and a `mod foo;` open a scope too, but nothing is emitted inside
/// them, so it makes no difference to what `f` sees.
pub(crate) fn walk_items<'ast>(
    items: &'ast [syn::Item],
    scopes: &mut Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    for item in items {
        match item {
            syn::Item::Struct(i) => emit_named(
                f,
                scopes,
                ItemKind::Struct,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Struct(&i.fields),
            ),
            syn::Item::Enum(i) => emit_named(
                f,
                scopes,
                ItemKind::Enum,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Enum(&i.variants),
            ),
            syn::Item::Union(i) => emit_named(
                f,
                scopes,
                ItemKind::Union,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Union(&i.fields),
            ),
            syn::Item::Fn(i) => emit_named(
                f,
                scopes,
                ItemKind::Fn,
                &i.sig.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Fn(&i.sig),
            ),
            syn::Item::Type(i) => emit_named(
                f,
                scopes,
                ItemKind::Type,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Other,
            ),
            syn::Item::Const(i) => emit_named(
                f,
                scopes,
                ItemKind::Const,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Other,
            ),
            syn::Item::Static(i) => emit_named(
                f,
                scopes,
                ItemKind::Static,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Other,
            ),
            syn::Item::Mod(i) => emit_named(
                f,
                scopes,
                ItemKind::Mod,
                &i.ident,
                &i.attrs,
                is_public(&i.vis),
                ItemShape::Other,
            ),
            syn::Item::Trait(i) => emit_trait(i, scopes, f),
            syn::Item::Impl(i) => emit_impl(i, scopes, f),
            _ => {}
        }

        if let Some(scope) = ItemScope::of(item) {
            let mark = scopes.enter(&scope);
            walk_scope_items(scope, scopes, f);
            scopes.exit(mark);
        }
    }
}

/// Emits what lies inside an item that opens a scope, while the scope is
/// entered.
fn walk_scope_items<'ast>(
    scope: ItemScope<'ast>,
    scopes: &mut Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    match scope {
        ItemScope::Mod(item) => {
            if let Some((_, nested)) = &item.content {
                walk_items(nested, scopes, f);
            }
        }
        // The body of a `fn` is never entered, and `mod foo;` names a file that
        // is checked on its own: nothing to emit inside either.
        ItemScope::Fn(_) => {}
        ItemScope::Impl(item) => walk_impl_items(item, scopes, f),
        ItemScope::Trait(item) => walk_trait_items(item, scopes, f),
    }
}

/// Emits a trait itself, before its scope is entered.
fn emit_trait<'ast>(
    item: &'ast syn::ItemTrait,
    scopes: &Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    emit_named(
        f,
        scopes,
        ItemKind::Trait,
        &item.ident,
        &item.attrs,
        is_public(&item.vis),
        ItemShape::Other,
    );
}

/// Emits the associated items of a trait; they inherit the trait's visibility.
fn walk_trait_items<'ast>(
    item: &'ast syn::ItemTrait,
    scopes: &Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    let trait_is_pub = is_public(&item.vis);
    for trait_item in &item.items {
        match trait_item {
            syn::TraitItem::Fn(m) => emit_named(
                f,
                scopes,
                ItemKind::Fn,
                &m.sig.ident,
                &m.attrs,
                trait_is_pub,
                ItemShape::Fn(&m.sig),
            ),
            syn::TraitItem::Const(c) => {
                emit_named(
                    f,
                    scopes,
                    ItemKind::Const,
                    &c.ident,
                    &c.attrs,
                    trait_is_pub,
                    ItemShape::Other,
                );
            }
            syn::TraitItem::Type(t) => {
                emit_named(
                    f,
                    scopes,
                    ItemKind::Type,
                    &t.ident,
                    &t.attrs,
                    trait_is_pub,
                    ItemShape::Other,
                );
            }
            _ => {}
        }
    }
}

/// Emits an `impl` block itself, before its scope is entered; it counts as
/// public.
fn emit_impl<'ast>(
    item: &'ast syn::ItemImpl,
    scopes: &Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    f(
        &ItemView {
            kind: ItemKind::Impl,
            name: normalize_rendered(&item.self_ty.to_token_stream().to_string()),
            ident: None,
            span: item.self_ty.span(),
            attrs: &item.attrs,
            is_pub: true,
            shape: ItemShape::Other,
        },
        scopes,
    );
}

/// Emits the items of an `impl` block; items of a trait impl count as public.
fn walk_impl_items<'ast>(
    item: &'ast syn::ItemImpl,
    scopes: &Suppressions,
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
) {
    let is_trait_impl = item.trait_.is_some();
    for impl_item in &item.items {
        match impl_item {
            syn::ImplItem::Fn(m) => emit_named(
                f,
                scopes,
                ItemKind::Fn,
                &m.sig.ident,
                &m.attrs,
                is_trait_impl || is_public(&m.vis),
                ItemShape::Fn(&m.sig),
            ),
            syn::ImplItem::Const(c) => emit_named(
                f,
                scopes,
                ItemKind::Const,
                &c.ident,
                &c.attrs,
                is_trait_impl || is_public(&c.vis),
                ItemShape::Other,
            ),
            syn::ImplItem::Type(t) => emit_named(
                f,
                scopes,
                ItemKind::Type,
                &t.ident,
                &t.attrs,
                is_trait_impl || is_public(&t.vis),
                ItemShape::Other,
            ),
            _ => {}
        }
    }
}

fn emit_named<'ast>(
    f: &mut impl FnMut(&ItemView<'ast>, &Suppressions),
    scopes: &Suppressions,
    kind: ItemKind,
    ident: &'ast syn::Ident,
    attrs: &'ast [syn::Attribute],
    is_pub: bool,
    shape: ItemShape<'ast>,
) {
    f(
        &ItemView {
            kind,
            name: ident.to_string(),
            ident: Some(ident),
            span: ident.span(),
            attrs,
            is_pub,
            shape,
        },
        scopes,
    );
}

/// Renders a path as `::` separated segments (generic arguments dropped).
pub(crate) fn render_path(path: &syn::Path) -> String {
    path.segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect::<Vec<_>>()
        .join("::")
}

/// Renders one attribute as its `::` separated path plus, for `#[derive(..)]`,
/// the paths inside the derive list.
pub(crate) fn render_attr(attr: &syn::Attribute) -> (String, Vec<String>) {
    let path = render_path(attr.path());
    let derives = if path == "derive" {
        attr.parse_args_with(
            syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
        )
        .map(|paths| paths.iter().map(render_path).collect())
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    (path, derives)
}

/// Normalizes a `ToTokens` rendering: no spaces around `<`, `>` and `::`, none
/// after `&`, exactly one space after `,`, and no `,` before a closing `>`
/// (`rustfmt` ends the type arguments it folds over several lines with one).
/// A one-element tuple `(A,)` is left as it is.
///
/// Every type a rule matches or reports goes through here, so the same type is
/// one string for every rule.
pub(crate) fn normalize_rendered(raw: &str) -> String {
    let mut s = raw.replace(" ::", "::").replace(":: ", "::");
    s = s.replace(" <", "<").replace("< ", "<");
    s = s.replace(" >", ">").replace("> ", ">");
    s = s.replace("& ", "&");
    s = s.replace(" ,", ",").replace(", ", ",").replace(',', ", ");
    s = s.replace(", >", ">");
    while s.contains("  ") {
        s = s.replace("  ", " ");
    }
    s.trim().to_string()
}

/// Renders a type as it is written, normalized for matching.
pub(crate) fn render_type(ty: &syn::Type) -> String {
    normalize_rendered(&ty.to_token_stream().to_string())
}

/// Renders a function's return type: `()` when there is none.
pub(crate) fn render_return_type(sig: &syn::Signature) -> String {
    match &sig.output {
        syn::ReturnType::Default => "()".to_string(),
        syn::ReturnType::Type(_, ty) => render_type(ty),
    }
}

fn build_violation(
    code: &'static str,
    rule_name: &str,
    severity: Severity,
    ctx: &FileContext,
    span: proc_macro2::Span,
    message: String,
    doc_ref: Option<&str>,
) -> Violation {
    let start = span.start();
    let location = Location::new(ctx.relative_path.clone(), start.line, start.column + 1);
    let mut violation = Violation::new(code, rule_name, severity, location, message);
    if let Some(doc) = doc_ref {
        violation = violation.with_doc_ref(doc);
    }
    violation
}

// ────────────────────────────────────────────
// Test support
// ────────────────────────────────────────────

#[cfg(test)]
mod test_support {
    use std::path::PathBuf;

    use crate::context::FileContext;
    use crate::manifest;
    use crate::packages::Packages;

    pub(super) fn parse_file(code: &str) -> syn::File {
        syn::parse_file(code).expect("test code should parse")
    }

    pub(super) fn make_ctx<'a>(path: &'a str, content: &'a str) -> FileContext<'a> {
        crate::test_utils::file_ctx(path, content, false)
    }

    // ── packages ──

    /// A virtual workspace manifest.
    pub(super) const VIRTUAL_ROOT: &str = "[workspace]\nmembers = [\"crates/*\"]\n";

    /// The dependency table of a package that depends on `crates/app-infra`.
    pub(super) const INFRA_DEPENDENCY: &str =
        "\n[dependencies]\napp-infra = { path = \"../app-infra\" }\n";

    /// A manifest of edition 2021 with `body` after its `[package]` table.
    pub(super) fn package_manifest(name: &str, body: &str) -> String {
        format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n{body}")
    }

    /// Links manifests, each as its directory (relative to the root) and its
    /// text, into the packages of a project.
    pub(super) fn link_packages(manifests: &[(&str, &str)]) -> Packages {
        let facts = manifests
            .iter()
            .map(|(dir, text)| {
                (
                    PathBuf::from(dir),
                    manifest::parse(text).expect("test manifest should parse"),
                )
            })
            .collect::<Vec<_>>();
        Packages::link(&facts).packages
    }

    /// A workspace of `crates/app-domain`, whose manifest has `domain_body`
    /// after its `[package]` table, and `crates/app-infra`.
    pub(super) fn app_packages(domain_body: &str) -> Packages {
        let domain = package_manifest("app-domain", domain_body);
        let infra = package_manifest("app-infra", "");
        link_packages(&[
            ("", VIRTUAL_ROOT),
            ("crates/app-domain", domain.as_str()),
            ("crates/app-infra", infra.as_str()),
        ])
    }

    /// Like [`make_ctx`], for a file of one of `packages`.
    pub(super) fn make_ctx_in<'a>(
        packages: &'a Packages,
        path: &'a str,
        content: &'a str,
    ) -> FileContext<'a> {
        make_ctx(path, content).with_packages(packages)
    }
}

// ────────────────────────────────────────────
// Tests (shared helpers)
// ────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::test_support::parse_file;
    use super::*;

    fn extract_use_tree(code: &str) -> syn::ItemUse {
        let file = parse_file(code);
        match file.items.into_iter().next() {
            Some(syn::Item::Use(u)) => u,
            _ => panic!("expected a use item"),
        }
    }

    // ── expand_use_tree ──

    #[test]
    fn expand_simple_path() {
        let item = extract_use_tree("use sqlx::Pool;");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].path, "sqlx::Pool");
    }

    #[test]
    fn expand_grouped_paths() {
        let item = extract_use_tree("use std::collections::{HashMap, BTreeMap};");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 2);
        let strs: Vec<&str> = paths.iter().map(|p| p.path.as_str()).collect();
        assert!(strs.contains(&"std::collections::HashMap"));
        assert!(strs.contains(&"std::collections::BTreeMap"));
    }

    #[test]
    fn expand_nested_group() {
        let item = extract_use_tree("use std::{collections::{HashMap, HashSet}, io::Read};");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 3);
        let strs: Vec<&str> = paths.iter().map(|p| p.path.as_str()).collect();
        assert!(strs.contains(&"std::collections::HashMap"));
        assert!(strs.contains(&"std::collections::HashSet"));
        assert!(strs.contains(&"std::io::Read"));
    }

    #[test]
    fn expand_glob() {
        let item = extract_use_tree("use sqlx::*;");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].path, "sqlx::*");
    }

    #[test]
    fn expand_rename() {
        let item = extract_use_tree("use sqlx::Pool as DbPool;");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].path, "sqlx::Pool");
    }

    #[test]
    fn expand_single_ident() {
        let item = extract_use_tree("use serde;");
        let paths = expand_use_tree(&item.tree, "");
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].path, "serde");
    }

    #[test]
    fn expand_self_in_group_keeps_the_written_path() {
        let item = extract_use_tree("use a::{self, B};");
        let paths = expand_use_tree(&item.tree, "");
        let strs: Vec<&str> = paths.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(strs, ["a::self", "a::B"]);
    }

    // ── inline_path_to_string ──

    fn parse_type_path(code: &str) -> syn::Path {
        match syn::parse_str::<syn::Type>(code).expect("test type should parse") {
            syn::Type::Path(tp) => tp.path,
            _ => panic!("expected a type path"),
        }
    }

    #[test]
    fn inline_path_multi_segment() {
        let path = parse_type_path("crate::infra::Db");
        assert_eq!(
            inline_path_to_string(&path).as_deref(),
            Some("crate::infra::Db")
        );
    }

    #[test]
    fn inline_path_drops_generic_arguments() {
        let path = parse_type_path("crate::infra::Db<T>");
        assert_eq!(
            inline_path_to_string(&path).as_deref(),
            Some("crate::infra::Db")
        );
    }

    #[test]
    fn inline_path_skips_single_segment() {
        let path = parse_type_path("Db");
        assert!(inline_path_to_string(&path).is_none());
    }

    #[test]
    fn inline_path_passes_self_and_super_through_verbatim() {
        // Resolving these relative to the current module is
        // `scope_dep::resolve_relative_target_scopes`'s job, not this
        // function's; it only flattens the `syn::Path` to a string.
        assert_eq!(
            inline_path_to_string(&parse_type_path("self::Db")).as_deref(),
            Some("self::Db")
        );
        assert_eq!(
            inline_path_to_string(&parse_type_path("super::Db")).as_deref(),
            Some("super::Db")
        );
    }

    // ── rendering helpers ──

    #[test]
    fn normalize_rendered_collapses_token_spacing() {
        assert_eq!(normalize_rendered("Result < T , E >"), "Result<T, E>");
        assert_eq!(
            normalize_rendered("Result < Vec < u8 > , AppError >"),
            "Result<Vec<u8>, AppError>"
        );
        assert_eq!(
            normalize_rendered("std :: string :: String"),
            "std::string::String"
        );
    }

    #[test]
    fn normalize_rendered_joins_a_reference_to_its_type() {
        assert_eq!(normalize_rendered("& str"), "&str");
        assert_eq!(normalize_rendered("& 'static str"), "&'static str");
        assert_eq!(normalize_rendered("& mut T"), "&mut T");
        assert_eq!(normalize_rendered("& & str"), "&&str");
        assert_eq!(
            normalize_rendered("Result < Vec < u8 > , & str >"),
            "Result<Vec<u8>, &str>"
        );
    }

    #[test]
    fn normalize_rendered_drops_the_comma_before_a_closing_angle() {
        assert_eq!(
            normalize_rendered("Result < User , String , >"),
            "Result<User, String>"
        );
        assert_eq!(
            normalize_rendered("Result < Vec < u8 > , AppError , >"),
            "Result<Vec<u8>, AppError>"
        );
    }

    #[test]
    fn normalize_rendered_leaves_a_one_element_tuple_alone() {
        assert_eq!(normalize_rendered("(A ,)"), "(A, )");
    }

    #[test]
    fn render_return_type_renders_references_without_a_space() {
        for (code, expected) in [
            ("fn f() -> &str { todo!() }", "&str"),
            ("fn f() -> &'static str { todo!() }", "&'static str"),
            ("fn f() -> &mut T { todo!() }", "&mut T"),
            ("fn f() -> Result<T, &str> { todo!() }", "Result<T, &str>"),
        ] {
            let item: syn::ItemFn = syn::parse_str(code).unwrap();
            assert_eq!(render_return_type(&item.sig), expected, "{code}");
        }
    }

    #[test]
    fn render_return_type_ignores_how_rustfmt_folds_the_type() {
        let item: syn::ItemFn =
            syn::parse_str("fn f() -> Result<\n    User,\n    String,\n> { todo!() }").unwrap();
        assert_eq!(render_return_type(&item.sig), "Result<User, String>");
    }

    #[test]
    fn render_return_type_normalizes_generic_args() {
        let item: syn::ItemFn =
            syn::parse_str("fn f() -> Result<Vec<u8>, AppError> { todo!() }").unwrap();
        assert_eq!(render_return_type(&item.sig), "Result<Vec<u8>, AppError>");

        let unit: syn::ItemFn = syn::parse_str("fn f() {}").unwrap();
        assert_eq!(render_return_type(&unit.sig), "()");
    }

    // ── typed_names ──

    /// What `typed_names` lists for every item of `code`, one string each:
    /// the position, the name (`Variant.field` for an enum) and the type.
    fn typed_names_of(code: &str) -> Vec<String> {
        let file = parse_file(code);
        let mut scopes = Suppressions::new("deny-type", "ALD013", []);
        let mut listed = Vec::new();
        walk_items(&file.items, &mut scopes, &mut |view, _| {
            for typed in view.typed_names() {
                let name = match typed.variant {
                    Some(variant) => format!("{variant}.{}", typed.ident),
                    None => typed.ident.to_string(),
                };
                listed.push(format!(
                    "{} {name}: {}",
                    typed.position,
                    render_type(typed.ty)
                ));
            }
        });
        listed
    }

    #[test]
    fn typed_names_lists_the_named_fields_of_a_struct_and_a_union() {
        assert_eq!(
            typed_names_of("struct S { a: String, b: &'static str }\nunion U { x: u32 }"),
            ["field a: String", "field b: &'static str", "field x: u32"]
        );
    }

    #[test]
    fn typed_names_skips_what_has_no_name_to_match() {
        let tuple_and_unit = typed_names_of("struct S(String, u32);\nstruct U;");
        assert!(tuple_and_unit.is_empty());

        let not_declaring_names = typed_names_of("const A: &str = \"\";\ntype T = String;");
        assert!(not_declaring_names.is_empty());
    }

    #[test]
    fn typed_names_lists_the_named_fields_of_every_enum_variant() {
        let code = "enum E { Unit, Tuple(String), Named { id: String, n: u8 } }";
        assert_eq!(
            typed_names_of(code),
            ["field Named.id: String", "field Named.n: u8"]
        );
    }

    #[test]
    fn typed_names_lists_the_plain_parameters_of_a_function() {
        let code = "fn f(a: String, mut b: Vec<u8>, (c, d): (u8, u8), _: u8) {}\n\
                    impl S {\n    fn m(&self, e: &str) {}\n}\n\
                    trait T {\n    fn t(f: u8);\n}";
        assert_eq!(
            typed_names_of(code),
            [
                "param a: String",
                "param b: Vec<u8>",
                "param e: &str",
                "param f: u8",
            ]
        );
    }

    #[test]
    fn typed_names_does_not_enter_function_bodies() {
        assert_eq!(
            typed_names_of("fn f(a: u8) {\n    struct S { b: u8 }\n    fn g(c: u8) {}\n}"),
            ["param a: u8"]
        );
    }

    #[test]
    fn render_attr_extracts_derive_paths() {
        let item: syn::ItemStruct =
            syn::parse_str("#[derive(Debug, sqlx::FromRow)]\nstruct S;").unwrap();
        let (path, derives) = render_attr(&item.attrs[0]);
        assert_eq!(path, "derive");
        assert_eq!(
            derives,
            vec!["Debug".to_string(), "sqlx::FromRow".to_string()]
        );

        let f: syn::ItemFn = syn::parse_str("#[tracing::instrument]\nfn f() {}").unwrap();
        let (path, derives) = render_attr(&f.attrs[0]);
        assert_eq!(path, "tracing::instrument");
        assert!(derives.is_empty());
    }
}
