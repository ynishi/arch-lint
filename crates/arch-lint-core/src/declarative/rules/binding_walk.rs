//! The walk of one file for the rules that read a path against the names the
//! file binds: `restrict-use` (`ALD001`), the scope rules (`ALD003`,
//! `ALD004`) and the scope graph collector.
//!
//! Two decisions are made here and nowhere else:
//!
//! - which syntax opens a frame of names (a module, a block, a generic
//!   parameter list, an `impl`, ...), so that [`UseBindings`] answers the same
//!   question for every rule at the same position;
//! - which module the walk is in: the file's own module path plus the names of
//!   the inline `mod` blocks entered, so that a `self::` / `super::` path is
//!   rewritten against the module the frame of names belongs to.
//!
//! The two are kept in step: the module frames of [`UseBindings`], less the
//! file's own, are exactly the inline `mod` blocks of the module path. A
//! `super::` that [`UseBindings`] lifts a path by is therefore a `super::` that
//! the module path can pop, so a path lifted to the module it is read in gives
//! the same `crate::` path as the line it was lifted from.
//!
//! A rule implements [`PathSink`] and receives every `use` item and every path
//! together with a [`WalkCtx`]. It never opens a frame or tracks a module
//! itself, so two rules cannot disagree about either.
//!
//! Which item opens a suppression (`#[arch_lint::allow(..)]`) scope is not
//! decided here either: it is [`ItemScope::of`]. The walk announces every item
//! that answers `Some` through [`PathSink::enter_item`] and
//! [`PathSink::exit_item`], and a sink opens a scope for each item it is
//! announced, so it never picks among the kinds itself.

use syn::visit::Visit;

use super::allow_scope::ItemScope;
use super::use_bindings::{Mark, UseBindings};

/// The state of the walk at the position a callback is called for.
pub(crate) struct WalkCtx<'w> {
    bindings: &'w UseBindings,
    module: Option<&'w [String]>,
}

impl<'w> WalkCtx<'w> {
    /// The names bound at this position.
    pub(crate) fn bindings(&self) -> &'w UseBindings {
        self.bindings
    }

    /// The module at this position, relative to the crate root: the file's own
    /// module path followed by the inline `mod` blocks entered. `None` when the
    /// file has no crate-relative module path
    /// ([`FileContext::crate_module`](crate::FileContext::crate_module)), in
    /// which case `self::` / `super::` paths never resolve.
    pub(crate) fn module(&self) -> Option<&'w [String]> {
        self.module
    }
}

/// What a rule receives from [`walk_file`].
pub(crate) trait PathSink {
    /// An item that opens an allow scope is entered, wherever it is: at the top
    /// of the file, in an inline `mod` or in a block. Called before the item's
    /// name frames are opened.
    fn enter_item(&mut self, item: &ItemScope<'_>);

    /// The item is left. Called after the item's name frames are closed, so
    /// that enter and exit nest the way the item does.
    fn exit_item(&mut self, item: &ItemScope<'_>);

    /// A `use` item, before the walk descends into it.
    fn use_item(&mut self, node: &syn::ItemUse, at: &WalkCtx<'_>);

    /// A path outside a `use` item (an expression, a type, a bound, an
    /// attribute). Paths nested in its generic arguments are visited
    /// separately, after this call.
    fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>);
}

/// Walks `ast` and calls `sink` for every item entered or left, `use` item and
/// path, in the order `syn` visits them.
///
/// `file_module` is the module path of the file itself
/// ([`FileContext::crate_module`](crate::FileContext::crate_module)).
pub(crate) fn walk_file<S: PathSink>(
    ast: &syn::File,
    file_module: Option<&[String]>,
    sink: &mut S,
) {
    let mut walk = BindingWalk {
        sink,
        bindings: UseBindings::default(),
        module: file_module.map(<[String]>::to_vec),
    };
    walk.visit_file(ast);
}

/// The visitor behind [`walk_file`]: the frames of names and the module stack
/// of one file, and the sink they are reported to.
struct BindingWalk<'s, S> {
    sink: &'s mut S,
    bindings: UseBindings,
    /// `None` when the file has no crate-relative module path.
    module: Option<Vec<String>>,
}

impl<S: PathSink> BindingWalk<'_, S> {
    /// Runs `body` inside the name frame that `frame` opens, and leaves the
    /// frame afterwards, so the two cannot drift apart.
    fn scoped(
        &mut self,
        frame: impl FnOnce(&mut UseBindings) -> Mark,
        body: impl FnOnce(&mut Self),
    ) {
        let mark = frame(&mut self.bindings);
        body(self);
        self.bindings.exit(mark);
    }

    /// Opens only the frame for the type parameters of `generics`.
    fn with_generics(&mut self, generics: &syn::Generics, body: impl FnOnce(&mut Self)) {
        self.scoped(|bindings| bindings.enter_generics(generics), body);
    }

    /// Opens the frame for the type parameters of a struct, enum, union or
    /// trait, where `Self` is the item itself and not an enclosing `impl`.
    fn with_own_self(&mut self, generics: &syn::Generics, body: impl FnOnce(&mut Self)) {
        self.scoped(
            |bindings| {
                let mark = bindings.enter_generics(generics);
                bindings.hide_self();
                mark
            },
            body,
        );
    }

    fn push_module(&mut self, name: &syn::Ident) {
        if let Some(module) = &mut self.module {
            module.push(name.to_string());
        }
    }

    fn pop_module(&mut self) {
        if let Some(module) = &mut self.module {
            module.pop();
        }
    }
}

impl<'ast, S: PathSink> Visit<'ast> for BindingWalk<'_, S> {
    fn visit_file(&mut self, node: &'ast syn::File) {
        self.scoped(
            |bindings| bindings.enter_module(&node.items),
            |v| syn::visit::visit_file(v, node),
        );
    }

    /// Every item passes through here, wherever it is (the file, an inline
    /// `mod`, a block), so this is the one place the walk announces items, and
    /// [`ItemScope::of`] the one place that says which. The announcement
    /// wraps the per-kind hooks below, so it is made before the item's name
    /// frames are opened and its exit after they are closed.
    fn visit_item(&mut self, node: &'ast syn::Item) {
        let Some(scope) = ItemScope::of(node) else {
            syn::visit::visit_item(self, node);
            return;
        };
        self.sink.enter_item(&scope);
        syn::visit::visit_item(self, node);
        self.sink.exit_item(&scope);
    }

    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        self.scoped(
            |bindings| match &node.content {
                Some((_, items)) => bindings.enter_module(items),
                // `mod foo;` has no body to scope: bind no names.
                None => bindings.enter_block(&[]),
            },
            |v| {
                // Only a `mod` with a body is a module the paths inside it
                // are relative to; `mod foo;` is another file.
                let inline = node.content.is_some();
                if inline {
                    v.push_module(&node.ident);
                }
                syn::visit::visit_item_mod(v, node);
                if inline {
                    v.pop_module();
                }
            },
        );
    }

    fn visit_block(&mut self, node: &'ast syn::Block) {
        self.scoped(
            |bindings| bindings.enter_block(&node.stmts),
            |v| syn::visit::visit_block(v, node),
        );
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.scoped(
            |bindings| bindings.enter_generics(&node.sig.generics),
            |v| syn::visit::visit_item_fn(v, node),
        );
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        self.scoped(
            |bindings| {
                // `Self` is bound inside the generics, so a type parameter
                // as the self type is seen; `exit` leaves both frames.
                let mark = bindings.enter_generics(&node.generics);
                bindings.enter_self(&node.self_ty);
                mark
            },
            |v| syn::visit::visit_item_impl(v, node),
        );
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        self.scoped(
            |bindings| {
                let mark = bindings.enter_generics(&node.generics);
                bindings.hide_self();
                mark
            },
            |v| syn::visit::visit_item_trait(v, node),
        );
    }

    fn visit_item_struct(&mut self, node: &'ast syn::ItemStruct) {
        self.with_own_self(&node.generics, |v| syn::visit::visit_item_struct(v, node));
    }

    fn visit_item_enum(&mut self, node: &'ast syn::ItemEnum) {
        self.with_own_self(&node.generics, |v| syn::visit::visit_item_enum(v, node));
    }

    fn visit_item_union(&mut self, node: &'ast syn::ItemUnion) {
        self.with_own_self(&node.generics, |v| syn::visit::visit_item_union(v, node));
    }

    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        self.with_generics(&node.generics, |v| syn::visit::visit_item_type(v, node));
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.with_generics(&node.sig.generics, |v| {
            syn::visit::visit_impl_item_fn(v, node);
        });
    }

    fn visit_impl_item_type(&mut self, node: &'ast syn::ImplItemType) {
        self.with_generics(&node.generics, |v| {
            syn::visit::visit_impl_item_type(v, node);
        });
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        self.with_generics(&node.sig.generics, |v| {
            syn::visit::visit_trait_item_fn(v, node);
        });
    }

    fn visit_trait_item_type(&mut self, node: &'ast syn::TraitItemType) {
        self.with_generics(&node.generics, |v| {
            syn::visit::visit_trait_item_type(v, node);
        });
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        let at = WalkCtx {
            bindings: &self.bindings,
            module: self.module.as_deref(),
        };
        self.sink.use_item(node, &at);
        syn::visit::visit_item_use(self, node);
    }

    fn visit_path(&mut self, node: &'ast syn::Path) {
        // `use` items hold `UseTree`s, not `syn::Path`s, so a `use` is never
        // announced here as well.
        let at = WalkCtx {
            bindings: &self.bindings,
            module: self.module.as_deref(),
        };
        self.sink.path(node, &at);
        syn::visit::visit_path(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::super::render_path;
    use super::super::scope_dep::resolve_relative_target_scopes;
    use super::super::test_support::parse_file;
    use super::super::use_bindings::{CheckedPath, Resolution};
    use super::*;
    use crate::declarative::model::{DeclarativeConfig, GlobPattern, Scope, ScopeName};

    fn label(item: &ItemScope<'_>) -> String {
        match item {
            ItemScope::Mod(m) => format!("mod {}", m.ident),
            ItemScope::Fn(f) => format!("fn {}", f.sig.ident),
            ItemScope::Impl(_) => "impl".to_string(),
            ItemScope::Trait(t) => format!("trait {}", t.ident),
        }
    }

    fn module_label(at: &WalkCtx<'_>) -> String {
        at.module()
            .map_or_else(|| "-".to_string(), |m| m.join("::"))
    }

    /// Records every callback as one line.
    #[derive(Default)]
    struct Recorder {
        events: Vec<String>,
    }

    impl PathSink for Recorder {
        fn enter_item(&mut self, item: &ItemScope<'_>) {
            self.events.push(format!("enter {}", label(item)));
        }

        fn exit_item(&mut self, item: &ItemScope<'_>) {
            self.events.push(format!("exit {}", label(item)));
        }

        fn use_item(&mut self, _node: &syn::ItemUse, at: &WalkCtx<'_>) {
            self.events.push(format!("use @{}", module_label(at)));
        }

        fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>) {
            // One-segment paths (`u8`, `S`) are not what these tests are about.
            if node.segments.len() > 1 {
                self.events
                    .push(format!("path {} @{}", render_path(node), module_label(at)));
            }
        }
    }

    fn walk(code: &str, file_module: Option<&[String]>) -> Vec<String> {
        let ast = parse_file(code);
        let mut recorder = Recorder::default();
        walk_file(&ast, file_module, &mut recorder);
        recorder.events
    }

    fn module(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn items_are_announced_around_what_they_contain() {
        let events = walk(
            "mod m { fn f() { a::b(); } }\ntrait T { fn g() { c::d(); } }\nstruct S;\nimpl S { fn h() { e::f(); } }",
            Some(&module(&["x"])),
        );

        assert_eq!(
            events,
            [
                "enter mod m",
                "enter fn f",
                "path a::b @x::m",
                "exit fn f",
                "exit mod m",
                "enter trait T",
                "path c::d @x",
                "exit trait T",
                "enter impl",
                "path e::f @x",
                "exit impl",
            ]
        );
    }

    #[test]
    fn item_in_a_block_is_announced() {
        let events = walk(
            "fn f() { trait L { fn g() { a::b(); } } }",
            Some(&module(&["x"])),
        );

        assert_eq!(
            events,
            [
                "enter fn f",
                "enter trait L",
                "path a::b @x",
                "exit trait L",
                "exit fn f",
            ]
        );
    }

    #[test]
    fn module_grows_inside_an_inline_mod_and_shrinks_after_it() {
        let events = walk(
            "mod a { use p::q; mod b { fn f() { r::s(); } } }\nfn g() { t::u(); }",
            Some(&module(&["x"])),
        );
        let seen: Vec<&str> = events
            .iter()
            .filter(|e| e.starts_with("use") || e.starts_with("path"))
            .map(String::as_str)
            .collect();

        assert_eq!(seen, ["use @x::a", "path r::s @x::a::b", "path t::u @x"]);
    }

    #[test]
    fn mod_without_a_body_is_announced_but_does_not_grow_the_module() {
        let events = walk("mod foo;\nfn f() { a::b(); }", Some(&module(&["x"])));

        assert_eq!(
            events,
            [
                "enter mod foo",
                "exit mod foo",
                "enter fn f",
                "path a::b @x",
                "exit fn f"
            ]
        );
    }

    #[test]
    fn module_stays_none_for_a_file_without_a_module_path() {
        let events = walk("mod m { fn f() { a::b(); } }\nuse c::d;", None);
        let seen: Vec<&str> = events
            .iter()
            .filter(|e| e.starts_with("use") || e.starts_with("path"))
            .map(String::as_str)
            .collect();

        assert_eq!(seen, ["path a::b @-", "use @-"]);
    }

    #[test]
    fn crate_root_file_module_is_empty_not_none() {
        let events = walk("fn f() { a::b(); }", Some(&[]));
        assert!(events.contains(&"path a::b @".to_string()), "{events:?}");
    }

    /// Resolves every multi-segment path against the bindings the walk holds.
    #[derive(Default)]
    struct Resolver {
        found: Vec<Resolution>,
    }

    impl PathSink for Resolver {
        fn enter_item(&mut self, _item: &ItemScope<'_>) {}

        fn exit_item(&mut self, _item: &ItemScope<'_>) {}

        fn use_item(&mut self, _node: &syn::ItemUse, _at: &WalkCtx<'_>) {}

        fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>) {
            if node.segments.len() > 1 {
                self.found.push(at.bindings().resolve(node));
            }
        }
    }

    #[test]
    fn bindings_follow_the_frames_the_walk_opens() {
        // The import is seen in a fn, hidden by a type parameter, and not seen
        // inside a nested module.
        let ast = parse_file(
            "use a::B;\nfn f() { B::c(); }\nfn g<B>() { B::c(); }\nmod m { fn h() { B::c(); } }",
        );
        let mut resolver = Resolver::default();
        walk_file(&ast, Some(&[]), &mut resolver);

        let found: Vec<String> = resolver.found.iter().map(shown).collect();
        assert_eq!(found, ["a::B::c [a::B]", "local", "unbound"]);
    }

    /// A resolution as one line: the full path and the lines that were checked.
    fn shown(resolution: &Resolution) -> String {
        match resolution {
            Resolution::Imported { decided, full } => {
                let lines: Vec<&str> = decided.iter().map(CheckedPath::as_written).collect();
                format!("{} [{}]", full.path(), lines.join(", "))
            }
            Resolution::Local => "local".to_string(),
            Resolution::Written(_) => "unbound".to_string(),
        }
    }

    /// Resolves every multi-segment path, with the module the walk is in.
    #[derive(Default)]
    struct ResolverAt {
        found: Vec<(Option<Vec<String>>, Resolution)>,
    }

    impl PathSink for ResolverAt {
        fn enter_item(&mut self, _item: &ItemScope<'_>) {}

        fn exit_item(&mut self, _item: &ItemScope<'_>) {}

        fn use_item(&mut self, _node: &syn::ItemUse, _at: &WalkCtx<'_>) {}

        fn path(&mut self, node: &syn::Path, at: &WalkCtx<'_>) {
            if node.segments.len() > 1 {
                self.found.push((
                    at.module().map(<[String]>::to_vec),
                    at.bindings().resolve(node),
                ));
            }
        }
    }

    /// The frames of names and the module path of the walk stay in step: a
    /// `use super::Helper;` through two inline modules reaches, once rewritten
    /// against the module the walk is in, the same `crate::` path as the same
    /// line at the top of the file.
    #[test]
    fn lifted_super_paths_agree_with_the_module_path_of_the_walk() {
        let ast = parse_file(
            "use super::Helper;\nfn g() { Helper::new(); }\n\
             mod a { use super::Helper; fn g() { Helper::new(); }\n\
             mod b { use super::Helper; fn f() { Helper::new(); } } }",
        );
        let mut resolver = ResolverAt::default();
        walk_file(&ast, Some(&module(&["domain", "service"])), &mut resolver);

        let config = DeclarativeConfig::new(
            vec![Scope::new(
                ScopeName::new("helper").unwrap(),
                vec![GlobPattern::new("src/domain/Helper/**").unwrap()],
            )],
            vec![],
            vec![],
            vec![],
        )
        .unwrap();
        assert_eq!(resolver.found.len(), 3);
        for (at, resolution) in &resolver.found {
            let Resolution::Imported { full, .. } = resolution else {
                panic!("expected an import, got {resolution:?}");
            };
            let scopes = resolve_relative_target_scopes(
                &config,
                std::path::Path::new(""),
                at.as_deref(),
                full.clone(),
            );
            let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
            assert_eq!(names, ["helper"], "{at:?} {}", full.path());
        }
    }
}
