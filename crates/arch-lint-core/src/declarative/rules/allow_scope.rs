//! Which items open an `#[arch_lint::allow(..)]` scope for the declarative
//! rules: the one place this is decided.
//!
//! The rules used to decide it each for themselves, from the item kinds they
//! happened to match on, and so disagreed: an allow on a `trait` suppressed the
//! scope graph but not `restrict-use`, and a `mod foo;` opened a scope for the
//! per-file rules but not for the graph. Every walker now asks
//! [`ItemScope::of`] and is handed an [`ItemScope`] for the items that open
//! one, so adding or changing a kind is a change here and nowhere else.
//!
//! What opening a scope does is not decided here: `Suppressions::enter` (in
//! `suppress`) maps each kind onto the rule trackers, and the graph collector
//! records the item's directives.

/// An item whose `#[arch_lint::allow(..)]` covers everything inside it, its own
/// attributes and signature included.
#[derive(Clone, Copy)]
pub(crate) enum ItemScope<'a> {
    /// A `mod`, with or without a body. `mod foo;` covers only its own
    /// attributes: the file it names is checked on its own.
    Mod(&'a syn::ItemMod),
    /// A free `fn`.
    Fn(&'a syn::ItemFn),
    /// An `impl` block.
    Impl(&'a syn::ItemImpl),
    /// A `trait` definition.
    Trait(&'a syn::ItemTrait),
}

impl<'a> ItemScope<'a> {
    /// The item as a scope, or `None` when it opens none (`struct`, `enum`,
    /// `use`, `const`, ...).
    ///
    /// A method inside an `impl` or a `trait` is not an `Item`, so it is not
    /// asked here and opens no scope.
    pub(crate) fn of(item: &'a syn::Item) -> Option<Self> {
        match item {
            syn::Item::Mod(node) => Some(Self::Mod(node)),
            syn::Item::Fn(node) => Some(Self::Fn(node)),
            syn::Item::Impl(node) => Some(Self::Impl(node)),
            syn::Item::Trait(node) => Some(Self::Trait(node)),
            _ => None,
        }
    }

    /// The attributes the scope reads its allow directives from.
    pub(crate) fn attrs(&self) -> &'a [syn::Attribute] {
        match *self {
            Self::Mod(node) => &node.attrs,
            Self::Fn(node) => &node.attrs,
            Self::Impl(node) => &node.attrs,
            Self::Trait(node) => &node.attrs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kind of scope the first item of `code` opens, if it opens one.
    fn opens(code: &str) -> Option<&'static str> {
        let file: syn::File = syn::parse_file(code).expect("test code should parse");
        let item = file.items.first().expect("test code should hold an item");
        ItemScope::of(item).map(|scope| match scope {
            ItemScope::Mod(_) => "mod",
            ItemScope::Fn(_) => "fn",
            ItemScope::Impl(_) => "impl",
            ItemScope::Trait(_) => "trait",
        })
    }

    #[test]
    fn of_answers_for_every_item_kind() {
        let scopes = [
            ("mod m {}", "mod"),
            ("mod m;", "mod"),
            ("fn f() {}", "fn"),
            ("impl S {}", "impl"),
            ("impl Tr for S {}", "impl"),
            ("trait T {}", "trait"),
        ];
        for (code, kind) in scopes {
            assert_eq!(opens(code), Some(kind), "{code}");
        }

        let not_scopes = [
            "struct S;",
            "enum E { A }",
            "union U { a: u8 }",
            "use a::b;",
            "const C: u8 = 0;",
            "static S: u8 = 0;",
            "type A = u8;",
            "extern crate a;",
            "macro_rules! m { () => {}; }",
        ];
        for code in not_scopes {
            assert_eq!(opens(code), None, "{code}");
        }
    }
}
