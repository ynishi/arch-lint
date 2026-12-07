//! Name bindings of one file: what the head of a path stands for.
//!
//! `use uuid::Uuid;` binds `Uuid` to `uuid::Uuid`, so `Uuid::new_v7()` is the
//! path `uuid::Uuid::new_v7` written short. [`UseBindings`] keeps a stack of
//! scopes (frames) while a visitor walks a file and [`UseBindings::resolve`]
//! turns the head of a path into that canonical form, so a rule can match what
//! the code means rather than what it spells. Only the first segment of a path
//! of two or more segments is looked up, and Rust looks it up in the type
//! namespace, so that is the only namespace tracked here: `fn`, `const` and
//! `static` items (value namespace) neither bind nor hide a name.
//!
//! Scopes follow the Rust Reference: a `mod` (and the file itself) sees only
//! its own names, never those of the enclosing module, unless it takes them
//! with `use super::X;` or `use super::*;` (below); a block, a generic
//! parameter list and an `impl` see their own names and everything outside.
//! The names of a scope are collected when it is entered, so the order of
//! the items inside does not matter. Within one frame a local item wins over
//! an import of the same name (the type namespace cannot hold both), and
//! either wins over a name that a glob brings.
//!
//! What it resolves: `use` (a name, a rename, `self` in a group),
//! `extern crate` (`extern crate self as me;` binds `me` to `crate`), items of
//! the type namespace (struct, enum, union, trait, type alias, `mod`), type
//! parameters, and `Self` inside an `impl`.
//!
//! `use super::X;` and `use super::*;` in a module of this file take the names
//! of the parent: what the parent imports (also with a `use` that is private),
//! and what it takes from its own parent by a glob. A target of the parent
//! that is relative (`super::Helper`) is lifted to the module that takes it
//! (`super::super::Helper`), and an item the parent declares itself
//! (`struct Item;`, `mod infra;`) is the relative path to it
//! (`super::Item`), the same as writing that path out. This does not go
//! past the file: a `use super::X;` at the top of a file, whose parent is
//! another file, stays as written.
//!
//! The walk that opens and closes the frames, and tracks the module they
//! belong to, is `binding_walk`; this module only holds the frames.
//!
//! # What the first segment of a path names
//!
//! A path that starts with a name no item or import of the file answers is
//! taken to start with a crate of the extern prelude. [`UseBindings::name_at`]
//! is the one place that decides it, and its answer, a [`Head`], travels with
//! the path ([`TargetPath`]) from there on: a rule never decides it again.
//!
//! - `crate`, `self`, `super`: [`Head::Anchored`], a module of this package
//! - a name the file declares or imports (a name that is only an import of
//!   itself, `use x;`, does not count): [`Head::Bound`]
//! - a leading `::`, or a name nothing answers: [`Head::Extern`]
//! - a name nothing answers *that could still be* answered by something the
//!   walk cannot see: [`Head::Unseen`]. A glob of the crate's own modules
//!   (`use crate::prelude::*;`), an item macro that names it or has a glob
//!   inside, or an `include!`-like macro brings in names that are not known.
//!   Globs of external crates and of the variants of an enum of the same
//!   frame bring none that matter, so they hide nothing. A glob hides the
//!   name a path in code starts with, and not the name a `use` line starts
//!   with (rustc stops a `use` line whose first segment a glob and a
//!   dependency both name); an item macro hides both.
//!
//! What it does not follow, so that a name which depends on any of these
//! resolves to what is written, or to nothing:
//!
//! - glob imports other than `use super::*;` at the top of a module: a
//!   `use uuid::*;`, and a `use super::*;` inside a block. They bind no name,
//!   and one of the crate's own modules makes the names it could bring
//!   [`Head::Unseen`]
//! - chains of `use crate::X` / `use self::X`: the target stays as written
//!   (`crate::Uuid`)
//! - `pub use` re-exports, type aliases (`type Id = uuid::Uuid;`) and
//!   bindings that cross files (`extern crate x as y;` in a crate root, a
//!   `use super::X;` at the top of a file)
//! - qualified self types (`<Uuid>::new_v7()`), method call syntax, and the
//!   inside of macros
//! - a glob in an inner block hides an outer named import, but such globs are
//!   not collected, so the outer import is still returned

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;

use proc_macro2::{Spacing, TokenStream, TokenTree};

use super::{expand_use_tree, is_relative_path, ResolvedUse, UseBinding};

/// What the first segment of a path names (see the module docs). Decided by
/// [`UseBindings::name_at`] and by the two structural constructors of
/// [`TargetPath`], nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Head {
    /// `crate`, `self` or `super`: a module of the package the file is in.
    Anchored,
    /// Nothing in the file can answer the name: a crate of the extern prelude.
    Extern,
    /// An item, a type parameter or an import of the file answers the name.
    Bound,
    /// Nothing the walk sees answers the name, but something it cannot see
    /// might.
    Unseen(HiddenBy),
}

/// What hid a name, for the debug log of a skipped reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HiddenBy {
    /// A glob import of the crate's own modules.
    Glob,
    /// An item macro that names it or has a glob inside.
    Macro,
    /// An `include!`-like macro.
    Include,
}

impl fmt::Display for HiddenBy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Glob => "a glob import",
            Self::Macro => "an item macro",
            Self::Include => "an include-like macro",
        })
    }
}

/// A path and what its first segment names.
///
/// The fields are private: a `TargetPath` is built from the answer of
/// [`UseBindings::name_at`] or by the two structural constructors, and carried
/// from there, never decided again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TargetPath {
    path: String,
    head: Head,
}

impl TargetPath {
    /// The path, `::` separated.
    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    /// What the first segment of the path names.
    pub(crate) fn head(&self) -> Head {
        self.head
    }

    /// A path with the head `name_at` decided for it.
    fn with_head(path: String, head: Head) -> Self {
        Self { path, head }
    }

    /// A `self::` / `super::` path made by [`lift`] or [`Found::seen_from_here`]:
    /// its head is `Anchored` by its shape.
    fn relative(path: String) -> Self {
        Self::with_head(path, Head::Anchored)
    }

    /// The crate `extern crate x;` names: `Extern`; `extern crate self;` is
    /// the crate root, `crate`, which is `Anchored`.
    fn extern_crate(ident: &syn::Ident) -> Self {
        if ident == "self" {
            Self::relative("crate".to_string())
        } else {
            Self::with_head(ident.to_string(), Head::Extern)
        }
    }

    /// The path that goes on from this one: `tail` is the rest of it, each
    /// segment with its leading `::`. The head is the same.
    fn appended(&self, tail: &str) -> Self {
        Self::with_head(format!("{}{tail}", self.path), self.head)
    }

    /// The same path read in a module `levels` below (see [`lift`]). The head
    /// is the same.
    fn lifted(&self, levels: usize) -> Self {
        Self::with_head(lift(&self.path, levels), self.head)
    }
}

/// A test writes the relative paths it passes to the resolution entry as
/// strings.
#[cfg(test)]
impl From<&str> for TargetPath {
    fn from(path: &str) -> Self {
        Self::relative(path.to_string())
    }
}

/// One `use` line (or `impl`) that gave a name its path, and that a rule has
/// already checked where it is written.
///
/// A rule that has an opinion on such a line has decided what the name stands
/// for, so it must not decide it again where the name is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckedPath {
    /// The path the line was checked as, as written: a `use` leaf, `a::self`
    /// for `{self}`, `super::*` for a glob, the self type of an `impl`.
    written: String,
    /// The path the line gave the name, relative to the module the line is
    /// written in: the same as `written` for a leaf, `a` for `{self}`,
    /// `super::X` for a glob that brought `X`.
    named: String,
    /// How many modules above the place of use the line is written in.
    up: usize,
    /// What the first segment of the line names. `written` and `named` start
    /// with the same segment.
    head: Head,
}

impl CheckedPath {
    /// The line as it is written, which is what a path pattern is matched
    /// against.
    pub(crate) fn as_written(&self) -> &str {
        &self.written
    }

    /// The line as seen from the module the name is used in: a `self::` /
    /// `super::` line is lifted by the modules between the two.
    fn as_seen_here(&self) -> Cow<'_, str> {
        if self.up == 0 {
            Cow::Borrowed(&self.written)
        } else {
            Cow::Owned(lift(&self.written, self.up))
        }
    }

    /// The line as seen from the module the name is used in, with what its
    /// first segment names.
    pub(crate) fn target_here(&self) -> TargetPath {
        TargetPath::with_head(self.as_seen_here().into_owned(), self.head)
    }

    fn lifted(&self, levels: usize) -> Self {
        Self {
            written: self.written.clone(),
            named: self.named.clone(),
            up: self.up + levels,
            head: self.head,
        }
    }

    /// The line for a path that goes on from the name it gave: `tail` is the
    /// rest of that path, each segment with its leading `::`.
    fn continued(&self, tail: &str) -> Self {
        let path = format!("{}{tail}", self.named);
        Self {
            written: path.clone(),
            named: path,
            up: self.up,
            head: self.head,
        }
    }
}

/// The lines that gave a name its path, the line of the name itself first.
/// Empty when no line was checked (`extern crate`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Checked(Vec<CheckedPath>);

impl Checked {
    pub(crate) fn iter(&self) -> impl Iterator<Item = &CheckedPath> {
        self.0.iter()
    }

    /// A line written in the module of the place of use: `written` is how it
    /// is written, `named` the path it gave the name.
    fn line(written: String, named: &TargetPath) -> Self {
        Self(vec![CheckedPath {
            written,
            named: named.path.clone(),
            up: 0,
            head: named.head,
        }])
    }

    fn lifted(&self, levels: usize) -> Self {
        Self(self.0.iter().map(|line| line.lifted(levels)).collect())
    }

    /// The lines of `rest_of_chain` after these.
    fn then(mut self, rest_of_chain: Self) -> Self {
        self.0.extend(rest_of_chain.0);
        self
    }

    /// The same lines for a path that goes on from the name (see
    /// [`CheckedPath::continued`]).
    fn continued(&self, tail: &str) -> Self {
        Self(self.0.iter().map(|line| line.continued(tail)).collect())
    }
}

/// What a name stands for in one frame.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    /// Made by `use`, `extern crate` or an `impl` (`Self`); `target` is the
    /// path it stands for, and a `self::` / `super::` one is relative to the
    /// module of the frame. `decided` are the lines a rule has already
    /// checked where the name was bound.
    Import {
        target: TargetPath,
        decided: Checked,
    },
    /// An item of the type namespace declared in the scope, or a type
    /// parameter. It hides an import of the same name from outside.
    Local,
}

impl Binding {
    /// Whether the binding is an import of the name itself: `use x;`,
    /// `use x::{self};`, `use x as x;` or `extern crate x;`.
    fn names_itself(&self, name: &str) -> bool {
        matches!(self, Self::Import { target, .. } if target.path == name)
    }
}

/// What a name `collect` found is, before its frame is pushed. It lives only in
/// [`Collected`] and in `settle`: a frame never holds one.
enum Claim {
    Bound(Binding),
    /// A `use` leaf kept as written: what its first segment names is decided
    /// once the frame is pushed, by `settle`.
    Pending(PendingUse),
}

/// A `use` leaf whose head is decided by `settle`.
struct PendingUse {
    /// The path of the line, as written (`a::self` for `{self}`).
    leaf_path: String,
    /// The path the leaf gives the name (`a` for `{self}`).
    target: String,
    /// Whether the `use` item has a leading `::`.
    leading_colon: bool,
}

/// What the head of a path resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolution {
    /// The head is bound by an import. `full` is its target followed by the
    /// remaining segments of the path (`uuid::Uuid::new_v7`), a `self::` /
    /// `super::` target relative to the module of the place of use; `decided`
    /// are the lines already checked where the name was bound.
    Imported { decided: Checked, full: TargetPath },
    /// The path means what is written: nothing binds its head to an import, or
    /// the head is a keyword, a leading `::` or a name nothing answers. The
    /// path carries what its head names.
    Written(TargetPath),
    /// The head is an item declared in the file, or a type parameter.
    Local,
}

/// One scope. Only a module (or the file) can hold a glob it follows: a glob
/// in a block is not followed.
enum Frame {
    Module(ModuleFrame),
    /// A block, a generic parameter list, the `Self` of an `impl`.
    Inner(InnerFrame),
}

impl Frame {
    fn names_mut(&mut self) -> &mut HashMap<String, Binding> {
        match self {
            Self::Module(module) => &mut module.names,
            Self::Inner(inner) => &mut inner.names,
        }
    }

    fn sight_mut(&mut self) -> &mut Sight {
        match self {
            Self::Module(module) => &mut module.sight,
            Self::Inner(inner) => &mut inner.sight,
        }
    }
}

/// A module (or the file): it does not see the names outside it.
struct ModuleFrame {
    names: HashMap<String, Binding>,
    /// The `use super::*;` lines, in the order they are written.
    globs: Vec<GlobSource>,
    sight: Sight,
}

struct InnerFrame {
    names: HashMap<String, Binding>,
    sight: Sight,
}

/// How much of the type namespace a frame shows. Two parts, because a use line
/// may (see [`Position`]) ignore the glob part but never the macro part.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Sight {
    globs: GlobCover,
    macros: MacroCover,
}

impl Sight {
    /// A frame that hides nothing: the one a frame has until `settle` decides.
    fn complete() -> Self {
        Self {
            globs: GlobCover::Complete,
            macros: MacroCover::Complete,
        }
    }
}

/// Whether the globs a frame does not follow hide names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobCover {
    Complete,
    /// A glob that could bring any name is not followed.
    Hidden,
}

/// Whether the item macros of a frame hide names.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MacroCover {
    Complete,
    /// The names that appear in the tokens of an item macro other than as the
    /// start of a path.
    Hides(BTreeSet<String>),
    /// An `include`-like macro: its content is not in its tokens.
    Opaque,
}

/// Where a path whose head is looked up is written. A path that starts a `use`
/// line and a path in code are both resolved by [`UseBindings::name_at`], and
/// may differ in whether a glob that is not followed can hide their head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    UseLine,
    Path,
}

impl Position {
    /// Whether a glob of the crate's own modules, which is not followed, hides
    /// the head of a path written here.
    ///
    /// Only a path in code is hidden by such a glob. rustc stops
    /// `mod p { pub mod b {} } use p::*; use b::x;` in a package that has a
    /// dependency `b` with E0659 ("a conflict between a name from a glob import
    /// and an outer scope during import or macro resolution"), so in a file that
    /// compiles the first segment of a `use` line is not a name a glob brings:
    /// a name that nothing else in the file answers is a crate. A path in code
    /// has no such rule, and a glob could bring the name it starts with.
    fn glob_hides(self) -> bool {
        matches!(self, Self::Path)
    }
}

/// One `use super::*;` line: whose names it brings, from how far, and the
/// line itself.
struct GlobSource {
    /// The module whose names the glob brings.
    module: ModuleAt,
    /// How many modules above the module of the glob that one is.
    up: usize,
    /// The line as written (`super::*`).
    written: String,
}

/// A glob leaf that is not followed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GlobHead {
    /// The glob, as written (`std::io::prelude::*`).
    path: String,
    /// Whether the `use` item has a leading `::`.
    leading_colon: bool,
}

impl GlobHead {
    /// The glob a `use` leaf is, if it is one: `a::*`. A leaf that binds no
    /// name and is no glob is `as _`.
    fn of(leaf: &ResolvedUse, leading_colon: bool) -> Option<Self> {
        if !leaf.path.ends_with("::*") {
            return None;
        }
        Some(Self {
            path: leaf.path.clone(),
            leading_colon,
        })
    }

    fn first_segment(&self) -> &str {
        first_segment(&self.path)
    }

    /// The name `Name` of a glob `Name::*` of two segments, which brings the
    /// variants of `Name` when that is an enum.
    fn variants_of(&self) -> Option<&str> {
        let name = self.path.strip_suffix("::*")?;
        (!name.contains("::")).then_some(name)
    }
}

/// An item-position macro invocation (`cfg_if! { .. }`), as far as what its
/// tokens say about the names it could define.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MacroItem {
    /// The last segment of the macro path.
    name: String,
    /// The identifiers with at least one occurrence not followed by `::`, groups
    /// walked recursively.
    defines: BTreeSet<String>,
    /// Whether a `::` immediately followed by `*` is anywhere in its tokens,
    /// groups walked recursively.
    has_glob: bool,
}

impl MacroItem {
    fn of(mac: &syn::Macro) -> Self {
        let name = mac
            .path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
            .unwrap_or_default();
        let mut defines = BTreeSet::new();
        let mut has_glob = false;
        scan_tokens(mac.tokens.clone(), &mut defines, &mut has_glob);
        Self {
            name,
            defines,
            has_glob,
        }
    }
}

/// Collects the identifiers of `stream` that are not only the start (or the
/// middle) of a path, and whether a glob (`::*`) is in it.
fn scan_tokens(stream: TokenStream, defines: &mut BTreeSet<String>, has_glob: &mut bool) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    for (at, tree) in tokens.iter().enumerate() {
        match tree {
            TokenTree::Group(group) => scan_tokens(group.stream(), defines, has_glob),
            TokenTree::Ident(ident) => {
                if !is_path_separator(&tokens, at + 1) {
                    defines.insert(ident.to_string());
                }
            }
            TokenTree::Punct(_) => {
                let star = matches!(
                    tokens.get(at + 2),
                    Some(TokenTree::Punct(punct)) if punct.as_char() == '*'
                );
                if star && is_path_separator(&tokens, at) {
                    *has_glob = true;
                }
            }
            TokenTree::Literal(_) => {}
        }
    }
}

/// Whether the tokens at `at` are a `::`: a `:` that is joint with the `:`
/// after it.
fn is_path_separator(tokens: &[TokenTree], at: usize) -> bool {
    matches!(
        (tokens.get(at), tokens.get(at + 1)),
        (Some(TokenTree::Punct(first)), Some(TokenTree::Punct(second)))
            if first.as_char() == ':'
                && first.spacing() == Spacing::Joint
                && second.as_char() == ':'
    )
}

/// The index of a module frame in the stack. Made only where a module frame
/// was found, so it never points at a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ModuleAt(usize);

/// Whether a module that was counted up to is in this file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Above {
    InFile(ModuleAt),
    /// The count ran out of modules: what is there is another file.
    OutsideFile,
}

/// The module `super` means for the frame about to be opened, decided once
/// when it is entered.
struct Origin {
    parent: Above,
}

/// A name found by a lookup, and where.
struct Found<'a> {
    binding: &'a Binding,
    /// How many modules above the place the lookup started the binding is in.
    up: usize,
    /// The globs the lookup went through to reach it, the first one passed
    /// first, each as a line of the module the lookup started in.
    through: Checked,
}

/// A binding as it is seen from the place the lookup started.
enum Seen {
    Import {
        target: TargetPath,
        decided: Checked,
    },
    Local,
}

impl Found<'_> {
    /// The binding as it is seen from where the lookup started. This is the
    /// one place that turns what another module bound into something the
    /// place of use can read: a relative target and the lines are lifted by
    /// the modules between, and an item of another module becomes the
    /// relative path to it (a `Local` there is not a `Local` here).
    fn seen_from_here(&self, name: &str) -> Seen {
        match self.binding {
            Binding::Import { target, decided } => Seen::Import {
                target: target.lifted(self.up),
                decided: self.through.clone().then(decided.lifted(self.up)),
            },
            Binding::Local if self.up == 0 => Seen::Local,
            Binding::Local => Seen::Import {
                target: TargetPath::relative(lift(&format!("self::{name}"), self.up)),
                decided: self.through.clone(),
            },
        }
    }

    /// The same finding, for a lookup that started `levels` modules lower.
    fn started_below(self, levels: usize) -> Self {
        Self {
            binding: self.binding,
            up: self.up + levels,
            through: self.through.lifted(levels),
        }
    }

    /// The same finding, reached through `glob` of the module the lookup
    /// started in.
    fn through_glob(self, glob: &GlobSource, name: &str) -> Self {
        let line = Checked::line(
            glob.written.clone(),
            &TargetPath::relative(lift(&format!("self::{name}"), glob.up)),
        );
        Self {
            binding: self.binding,
            up: self.up + glob.up,
            through: line.then(self.through.lifted(glob.up)),
        }
    }
}

/// What a lookup passes on the way to its answer, or to none.
#[derive(Default)]
struct Trail<'a> {
    /// The sight of every frame the lookup looked in without finding the name.
    sights: Vec<&'a Sight>,
    /// The first binding passed over because it is an import of the name itself
    /// ([`Pass::SelfNamed`]), seen from where the lookup started.
    passed: Option<Found<'a>>,
}

/// Which bindings a lookup passes over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// None: the first binding of the name is the answer.
    Nothing,
    /// An import of the name itself (`use x;`) is passed over: it says no more
    /// than the name does, so what the name is stays to be found.
    SelfNamed,
}

/// The answer of a lookup.
enum Lookup<'a> {
    Found(Found<'a>),
    NotFound(Trail<'a>),
}

/// The outcome of the one head judgment (see the module docs). Made only by
/// [`UseBindings::name_at`], once per call.
enum NameAt<'a> {
    /// `crate` / `self` / `super`.
    Anchored,
    /// A binding answers the name (an item, a type parameter, or an import
    /// that is not of the name itself, or an import of the name itself when
    /// another binding is found further out), and this is the first binding of
    /// the name, as #29's lookup returns it.
    Bound(Found<'a>),
    /// Nothing in the file answers the name, or only an import of the name
    /// itself (`use x;`, `use x::{self}`, `extern crate x;`), which the head
    /// judgment passes over.
    Free {
        head: FreeHead,
        /// The import of the name itself that was passed over, when there is
        /// one: `resolve` and `self_binding` follow it, as they would without
        /// the judgment.
        self_import: Option<Found<'a>>,
    },
}

/// What a name nothing answers is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FreeHead {
    Extern,
    Unseen(HiddenBy),
}

impl NameAt<'_> {
    /// The head. This is the one place `FreeHead` becomes a [`Head`].
    fn head(&self) -> Head {
        match self {
            Self::Anchored => Head::Anchored,
            Self::Bound(_) => Head::Bound,
            Self::Free {
                head: FreeHead::Extern,
                ..
            } => Head::Extern,
            Self::Free {
                head: FreeHead::Unseen(by),
                ..
            } => Head::Unseen(*by),
        }
    }
}

/// The names that the `use` leaves of the frame `settle` is running for bring
/// (other than an import of themselves), for the glob heads and the other
/// leaves to find. A frame holds none of them until `settle` has decided every
/// head.
struct PendingNames(BTreeSet<String>);

impl PendingNames {
    fn of(pending: &HashMap<String, PendingUse>) -> Self {
        Self(
            pending
                .iter()
                .filter(|(name, claim)| claim.target != **name)
                .map(|(name, _)| name.clone())
                .collect(),
        )
    }

    fn binds(&self, name: &str) -> bool {
        self.0.contains(name)
    }
}

/// Which kind of frame `collect` collects for. A glob is followed only in a
/// module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameKind {
    Module,
    Block,
}

/// The names and globs of one module, or block, as it is entered.
struct Collected {
    /// One claim per name: the first import stands, and an item wins over any
    /// import whatever the order.
    claims: HashMap<String, Claim>,
    /// The `use super::*;` lines that are followed (in a module only).
    globs: Vec<GlobSource>,
    /// Every other glob leaf.
    unfollowed_globs: Vec<GlobHead>,
    /// The enums the items declare: the names whose variants a glob of the
    /// same frame brings.
    enums: BTreeSet<String>,
    /// The item-position macro invocations (not `macro_rules!` definitions).
    macro_items: Vec<MacroItem>,
}

/// What `collect` found that a frame does not hold and `settle` decides.
struct Unsettled {
    pending: HashMap<String, PendingUse>,
    unfollowed_globs: Vec<GlobHead>,
    enums: BTreeSet<String>,
    macro_items: Vec<MacroItem>,
}

impl Unsettled {
    /// Whether a frame needs `settle` for any of it: an empty frame that
    /// declares no name is not pushed.
    fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.unfollowed_globs.is_empty() && self.macro_items.is_empty()
    }
}

impl Collected {
    /// What a frame holds (the names that are decided, the globs it follows)
    /// and what `settle` decides.
    fn split(self) -> (HashMap<String, Binding>, Vec<GlobSource>, Unsettled) {
        let mut names = HashMap::new();
        let mut pending = HashMap::new();
        for (name, claim) in self.claims {
            match claim {
                Claim::Bound(binding) => {
                    names.insert(name, binding);
                }
                Claim::Pending(claim) => {
                    pending.insert(name, claim);
                }
            }
        }
        let unsettled = Unsettled {
            pending,
            unfollowed_globs: self.unfollowed_globs,
            enums: self.enums,
            macro_items: self.macro_items,
        };
        (names, self.globs, unsettled)
    }
}

/// A `use` target that climbs with `super` and then names something:
/// `super::super::a::b` is two levels, the name `a` and the tail `::b`.
struct SuperTarget<'t> {
    levels: usize,
    name: &'t str,
    tail: &'t str,
}

impl<'t> SuperTarget<'t> {
    fn of(target: &'t str) -> Option<Self> {
        let (levels, rest) = strip_supers(target);
        if levels == 0 {
            return None;
        }
        let (name, tail) = rest.find("::").map_or((rest, ""), |at| rest.split_at(at));
        if name.is_empty() {
            return None;
        }
        Some(Self { levels, name, tail })
    }
}

/// A position in the frame stack, returned by the `enter_*` methods and
/// handed back to [`UseBindings::exit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Mark(usize);

/// The stack of name scopes of the file being walked.
///
/// The bottom frame is the file itself, a module; each inline `mod` with a
/// body adds one module frame, so the number of module frames above the
/// bottom one is the number of inline modules the walk is inside.
#[derive(Default)]
pub(crate) struct UseBindings {
    frames: Vec<Frame>,
}

impl UseBindings {
    /// Enters a module (or the file): its own names, and what it takes from
    /// its parent with `use super::`.
    pub(crate) fn enter_module(&mut self, items: &[syn::Item]) -> Mark {
        let origin = self.origin_for_module();
        let (names, globs, unsettled) = self
            .collect(&origin, FrameKind::Module, items.iter())
            .split();
        let mark = self.push(Frame::Module(ModuleFrame {
            names,
            globs,
            sight: Sight::complete(),
        }));
        self.settle(mark, unsettled);
        mark
    }

    /// Enters a block: the items declared in it, on top of everything
    /// outside. No frame is made when the block declares nothing and has
    /// nothing a frame would have to hide: a glob or an item macro does.
    pub(crate) fn enter_block(&mut self, stmts: &[syn::Stmt]) -> Mark {
        let origin = self.origin_for_block();
        let items = stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        // `collect` leaves a glob of a block unfollowed, so there are none to
        // hold here: a `use super::*;` there brings names that are not known.
        let (names, _, unsettled) = self.collect(&origin, FrameKind::Block, items).split();
        if names.is_empty() && unsettled.is_empty() {
            return Mark(self.frames.len());
        }
        let mark = self.push(Frame::Inner(InnerFrame {
            names,
            sight: Sight::complete(),
        }));
        self.settle(mark, unsettled);
        mark
    }

    /// Enters a generic parameter list: each type parameter hides an outside
    /// name. Const generics are values and lifetimes are not paths, so
    /// neither is recorded. No frame is made without a type parameter.
    pub(crate) fn enter_generics(&mut self, generics: &syn::Generics) -> Mark {
        let names = generics
            .params
            .iter()
            .filter_map(|param| match param {
                syn::GenericParam::Type(t) => Some((t.ident.to_string(), Binding::Local)),
                _ => None,
            })
            .collect();
        self.push_if_any(names)
    }

    /// Enters an `impl`: binds `Self` to the self type.
    ///
    /// A path self type whose head is imported gives `Self` that import
    /// (`impl Tr for Uuid` with `use uuid::Uuid;` makes `Self` `uuid::Uuid`);
    /// one whose head is not bound gives `Self` the path as written
    /// (`impl Tr for uuid::Uuid`). A local head, or a self type that is not a
    /// plain path, makes `Self` local. Call it inside [`Self::enter_generics`]
    /// so that a type parameter as the self type is seen as local.
    pub(crate) fn enter_self(&mut self, self_ty: &syn::Type) -> Mark {
        let binding = self.self_binding(self_ty);
        self.push(Frame::Inner(InnerFrame {
            names: HashMap::from([("Self".to_string(), binding)]),
            sight: Sight::complete(),
        }))
    }

    /// Enters a type item other than an `impl` (struct, enum, union, trait):
    /// `Self` inside it is that item, so it hides the `Self` of an enclosing
    /// `impl` (an item in a method body of `impl Tr for Uuid`).
    pub(crate) fn hide_self(&mut self) -> Mark {
        self.push(Frame::Inner(InnerFrame {
            names: HashMap::from([("Self".to_string(), Binding::Local)]),
            sight: Sight::complete(),
        }))
    }

    /// Leaves the frames entered since `mark` was taken.
    pub(crate) fn exit(&mut self, mark: Mark) {
        self.frames.truncate(mark.0);
    }

    /// Resolves the head of `path`.
    ///
    /// What the head names is decided once, by [`Self::name_at`]:
    ///
    /// - a path of one segment, one that starts with `crate`, `self` or
    ///   `super`, one with a leading `::`, and one whose head nothing binds to
    ///   an import is [`Resolution::Written`], carrying what its head names
    /// - a head that an item or a type parameter of the file answers is
    ///   [`Resolution::Local`]
    /// - a head that an import binds is [`Resolution::Imported`]
    ///
    /// The head is looked up from the innermost frame outwards, stopping after
    /// the first module frame and the names its `use super::*;` lines bring.
    /// `Self` is looked up like any other name.
    pub(crate) fn resolve(&self, path: &syn::Path) -> Resolution {
        let Some(first) = path.segments.first() else {
            return Resolution::Local;
        };
        let head = first.ident.to_string();
        let tail = join("", path.segments.iter().skip(1));
        let at = self.name_at(&head, path.leading_colon.is_some(), Position::Path);
        let named = at.head();
        let written = || Resolution::Written(TargetPath::with_head(format!("{head}{tail}"), named));
        if path.segments.len() < 2 {
            return written();
        }
        match at {
            NameAt::Anchored
            | NameAt::Free {
                self_import: None, ..
            } => written(),
            NameAt::Bound(found)
            | NameAt::Free {
                self_import: Some(found),
                ..
            } => match found.seen_from_here(&head) {
                Seen::Import { target, decided } => Resolution::Imported {
                    decided,
                    full: target.appended(&tail),
                },
                Seen::Local => Resolution::Local,
            },
        }
    }

    /// What the first segment of the path of a `use` line names: `path` is the
    /// path of one leaf of the `use` item, `leading_colon` whether the item
    /// starts with `::`.
    ///
    /// The walk calls its `use` callback inside the frame of the item, so this
    /// sees the same frames, and the same sights, as the heads `settle` decided
    /// for the names the line binds.
    pub(crate) fn use_line(&self, leading_colon: bool, path: &str) -> TargetPath {
        let at = self.name_at(first_segment(path), leading_colon, Position::UseLine);
        TargetPath::with_head(path.to_string(), at.head())
    }

    /// The one judgment of what the first segment of a path names (see the
    /// module docs). Every head is decided here, or by `name_at_settling`, which
    /// is this judgment for the frame that is being settled.
    ///
    /// - `crate`, `self`, `super`: `Anchored`
    /// - a leading `::`: `Free` with `Extern`
    /// - what [`Self::lookup`] finds, other than an import of the name itself:
    ///   `Bound`
    /// - otherwise `Free`: `Unseen` when a frame the lookup went through hides
    ///   the name (see [`hidden_by`]), `Extern` when none does. An import of the
    ///   name itself that was passed on the way is `self_import`.
    fn name_at(&self, name: &str, leading_colon: bool, position: Position) -> NameAt<'_> {
        if is_path_keyword(name) {
            return NameAt::Anchored;
        }
        if leading_colon {
            return NameAt::Free {
                head: FreeHead::Extern,
                self_import: None,
            };
        }
        match self.lookup(name) {
            Lookup::Found(found) => NameAt::Bound(found),
            Lookup::NotFound(trail) => {
                let head = match hidden_by(&trail.sights, name, position) {
                    Some(by) => FreeHead::Unseen(by),
                    None => FreeHead::Extern,
                };
                NameAt::Free {
                    head,
                    self_import: trail.passed,
                }
            }
        }
    }

    /// [`Self::name_at`] while `settle` runs: the frame it is for is pushed
    /// without the names of `pending` (the `use` leaves it has yet to decide the
    /// head of), which a named import would answer before a glob does. It
    /// returns the head and nothing else: a pending name has no binding yet to
    /// be found, so the answer would not be a whole `NameAt`. Only `settle` calls
    /// this.
    ///
    /// The sight of the frame being settled is what `settle` has decided so
    /// far: while the heads of its globs are decided, the glob part is
    /// `Complete`, and the macro part is the final one.
    fn name_at_settling(
        &self,
        name: &str,
        leading_colon: bool,
        position: Position,
        pending: &PendingNames,
    ) -> Head {
        if !is_path_keyword(name) && !leading_colon && pending.binds(name) {
            return Head::Bound;
        }
        self.name_at(name, leading_colon, position).head()
    }

    /// Looks `name` up from the innermost frame outwards, passing over an
    /// import of the name itself. A block is looked in and left; a module is
    /// looked in with its globs, and ends the lookup.
    ///
    /// What is found is what #29's lookup finds, the first binding of the name:
    /// an import of the name itself that was passed over, when another binding
    /// is found further out, is still the one returned (the head is `Bound`
    /// either way, and `resolve` and `self_binding` follow that binding).
    fn lookup(&self, name: &str) -> Lookup<'_> {
        let mut trail = Trail::default();
        for (index, frame) in self.frames.iter().enumerate().rev() {
            match frame {
                Frame::Inner(inner) => {
                    if let Some(found) = look_in(&inner.names, name, Pass::SelfNamed, &mut trail) {
                        return Lookup::Found(trail.passed.unwrap_or(found));
                    }
                    trail.sights.push(&inner.sight);
                }
                Frame::Module(_) => {
                    return match self.lookup_in_module(
                        ModuleAt(index),
                        name,
                        Pass::SelfNamed,
                        &mut trail,
                    ) {
                        Some(found) => Lookup::Found(trail.passed.unwrap_or(found)),
                        None => Lookup::NotFound(trail),
                    };
                }
            }
        }
        Lookup::NotFound(trail)
    }

    /// Looks `name` up in one module: its own names first, then the names of
    /// its globs in the order they are written. That order is what makes an
    /// item or a named import hide a name a glob brings.
    ///
    /// A module that does not answer adds its sight to `trail`, and so does
    /// each module of a glob.
    fn lookup_in_module<'a>(
        &'a self,
        at: ModuleAt,
        name: &str,
        pass: Pass,
        trail: &mut Trail<'a>,
    ) -> Option<Found<'a>> {
        let frame = self.module(at);
        if let Some(found) = look_in(&frame.names, name, pass, trail) {
            return Some(found);
        }
        for glob in &frame.globs {
            let passed_before = trail.passed.is_some();
            let found = self.lookup_in_module(glob.module, name, pass, trail);
            // What was passed over in the module the glob brings is seen from
            // here through the glob, whether or not something was found.
            if !passed_before {
                trail.passed = trail
                    .passed
                    .take()
                    .map(|passed| passed.through_glob(glob, name));
            }
            if let Some(found) = found {
                return Some(found.through_glob(glob, name));
            }
        }
        trail.sights.push(&frame.sight);
        None
    }

    /// The module frame at `at`.
    ///
    /// A `ModuleAt` is made only where a module frame was found, and frames
    /// leave the stack from the top only, so it always points at a module
    /// frame of the stack it was made from; anything else is a bug here.
    fn module(&self, at: ModuleAt) -> &ModuleFrame {
        match &self.frames[at.0] {
            Frame::Module(module) => module,
            Frame::Inner(_) => unreachable!("ModuleAt points at a module frame"),
        }
    }

    /// The nearest module frame below position `index` of the stack. Blocks
    /// are not counted: `super` of a module goes over the blocks it is in.
    fn module_below(&self, index: usize) -> Above {
        match self
            .frames
            .iter()
            .take(index)
            .rposition(|frame| matches!(frame, Frame::Module(_)))
        {
            Some(at) => Above::InFile(ModuleAt(at)),
            None => Above::OutsideFile,
        }
    }

    /// The module one level above `above`.
    fn parent_of(&self, above: Above) -> Above {
        match above {
            Above::InFile(at) => self.module_below(at.0),
            Above::OutsideFile => Above::OutsideFile,
        }
    }

    /// The `super` of a module about to be entered: the innermost module.
    fn origin_for_module(&self) -> Origin {
        Origin {
            parent: self.module_below(self.frames.len()),
        }
    }

    /// The `super` of a block about to be entered: the module above the
    /// innermost module, since a block is part of that module.
    fn origin_for_block(&self) -> Origin {
        Origin {
            parent: self.parent_of(self.module_below(self.frames.len())),
        }
    }

    /// The module `levels` (at least one) above the frame `origin` is for,
    /// or `OutsideFile` when the file has no such module. This is the one
    /// place that tells where the file ends.
    fn module_above(&self, origin: &Origin, levels: usize) -> Above {
        (1..levels).fold(origin.parent, |above, _| self.parent_of(above))
    }

    /// What a `use super^k::name::tail` leaf claims: what the parent binds for
    /// `name`, seen from the module that takes it, or the path as written
    /// (to be decided by `settle`) when that is not in this file or the parent
    /// does not bind it.
    fn bind_super(
        &self,
        origin: &Origin,
        sup: &SuperTarget<'_>,
        leaf: &ResolvedUse,
        binding: &UseBinding,
    ) -> Claim {
        let as_written = || pending_claim(leaf, binding, false);
        let Above::InFile(parent) = self.module_above(origin, sup.levels) else {
            return as_written();
        };
        let Some(found) =
            self.lookup_in_module(parent, sup.name, Pass::Nothing, &mut Trail::default())
        else {
            return as_written();
        };
        match found.started_below(sup.levels).seen_from_here(sup.name) {
            Seen::Import { target, decided } => Claim::Bound(Binding::Import {
                target: target.appended(sup.tail),
                decided: Checked::line(
                    leaf.path.clone(),
                    &TargetPath::relative(binding.target.clone()),
                )
                .then(decided),
            }),
            // The lookup started `levels` (at least one) modules below the
            // parent, so a name of the parent is never a `Local` from here:
            // it is the relative path to it.
            Seen::Local => as_written(),
        }
    }

    /// The `use super^k::*;` glob a leaf is, if it is one and the module it
    /// brings is in this file.
    fn glob_source(&self, origin: &Origin, path: &str) -> Option<GlobSource> {
        let (levels, rest) = strip_supers(path);
        if levels == 0 || rest != "*" {
            return None;
        }
        match self.module_above(origin, levels) {
            Above::InFile(module) => Some(GlobSource {
                module,
                up: levels,
                written: path.to_string(),
            }),
            Above::OutsideFile => None,
        }
    }

    /// Collects what the items of a module or a block declare: the
    /// type-namespace names, the globs that are followed, and the facts the
    /// frame needs to say what it hides.
    fn collect<'i>(
        &self,
        origin: &Origin,
        kind: FrameKind,
        items: impl Iterator<Item = &'i syn::Item>,
    ) -> Collected {
        let mut collected = Collected {
            claims: HashMap::new(),
            globs: Vec::new(),
            unfollowed_globs: Vec::new(),
            enums: BTreeSet::new(),
            macro_items: Vec::new(),
        };
        for item in items {
            self.collect_item(origin, kind, &mut collected, item);
        }
        collected
    }

    fn collect_item(
        &self,
        origin: &Origin,
        kind: FrameKind,
        collected: &mut Collected,
        item: &syn::Item,
    ) {
        match item {
            syn::Item::Use(u) => {
                let leading_colon = u.leading_colon.is_some();
                for leaf in expand_use_tree(&u.tree, "") {
                    self.collect_leaf(origin, kind, collected, &leaf, leading_colon);
                }
            }
            syn::Item::ExternCrate(e) => {
                let name = e.rename.as_ref().map_or(&e.ident, |(_, alias)| alias);
                // No rule checks an `extern crate` line, so nothing has decided
                // on the crate yet.
                collected
                    .claims
                    .entry(name.to_string())
                    .or_insert(Claim::Bound(Binding::Import {
                        target: TargetPath::extern_crate(&e.ident),
                        decided: Checked::default(),
                    }));
            }
            syn::Item::Struct(i) => declare(&mut collected.claims, &i.ident),
            syn::Item::Enum(i) => {
                declare(&mut collected.claims, &i.ident);
                collected.enums.insert(i.ident.to_string());
            }
            syn::Item::Union(i) => declare(&mut collected.claims, &i.ident),
            syn::Item::Trait(i) => declare(&mut collected.claims, &i.ident),
            syn::Item::Type(i) => declare(&mut collected.claims, &i.ident),
            syn::Item::Mod(i) => declare(&mut collected.claims, &i.ident),
            // A `macro_rules!` definition (which has an identifier) defines no
            // item by itself; an invocation might.
            syn::Item::Macro(m) if m.ident.is_none() => {
                collected.macro_items.push(MacroItem::of(&m.mac));
            }
            _ => {}
        }
    }

    fn collect_leaf(
        &self,
        origin: &Origin,
        kind: FrameKind,
        collected: &mut Collected,
        leaf: &ResolvedUse,
        leading_colon: bool,
    ) {
        let Some(binding) = &leaf.binding else {
            // A glob binds no name: it only says where more names come from. It
            // is followed only as `use super::*;` in a module; any other is
            // kept for what it could hide.
            if let (FrameKind::Module, Some(glob)) = (kind, self.glob_source(origin, &leaf.path)) {
                collected.globs.push(glob);
            } else if let Some(head) = GlobHead::of(leaf, leading_colon) {
                collected.unfollowed_globs.push(head);
            }
            return;
        };
        let claim = match SuperTarget::of(&binding.target) {
            Some(sup) => self.bind_super(origin, &sup, leaf, binding),
            None => pending_claim(leaf, binding, leading_colon),
        };
        // The first import of a name stands; a local item wins over any of
        // them whatever the order.
        collected
            .claims
            .entry(binding.name.clone())
            .or_insert(claim);
    }

    /// What `Self` is for an `impl` of `self_ty`: the self type, with what its
    /// head names, when it is a path; local otherwise.
    fn self_binding(&self, self_ty: &syn::Type) -> Binding {
        let syn::Type::Path(type_path) = self_ty else {
            return Binding::Local;
        };
        let path = &type_path.path;
        let Some(first) = path.segments.first() else {
            return Binding::Local;
        };
        if type_path.qself.is_some() {
            return Binding::Local;
        }
        let head = first.ident.to_string();
        let tail = join("", path.segments.iter().skip(1));
        let at = self.name_at(&head, path.leading_colon.is_some(), Position::Path);
        let named = at.head();
        let (target, head_lines) = match at {
            NameAt::Bound(found)
            | NameAt::Free {
                self_import: Some(found),
                ..
            } => match found.seen_from_here(&head) {
                Seen::Import { target, decided } => {
                    (target.appended(&tail), decided.continued(&tail))
                }
                Seen::Local => return Binding::Local,
            },
            NameAt::Anchored
            | NameAt::Free {
                self_import: None, ..
            } => (
                TargetPath::with_head(format!("{head}{tail}"), named),
                Checked::default(),
            ),
        };
        // The self type was checked as a path where the `impl` names it, and
        // the lines that gave its head the path went on to it.
        Binding::Import {
            decided: Checked::line(target.path.clone(), &target).then(head_lines),
            target,
        }
    }

    /// Decides what the frame at `at`, which was just pushed with its decided
    /// names, hides, and what each of its `use` leaves that was kept as
    /// written names. A frame holds no undecided name, so this is the only way
    /// a head is decided for a frame, and it runs before the walk goes on:
    ///
    /// 1. What the item macros hide (`macro_cover_of`), which needs no lookup.
    /// 2. The heads of the globs that are not followed, by `name_at_settling`
    ///    (the macro part of the sight is now the final one), and from them
    ///    what the globs hide (`glob_cover_of`).
    /// 3. The head of each leaf kept as written, with the sight of 1 and 2.
    fn settle(&mut self, at: Mark, unsettled: Unsettled) {
        let Unsettled {
            pending,
            unfollowed_globs,
            enums,
            macro_items,
        } = unsettled;
        let named = PendingNames::of(&pending);

        let macros = macro_cover_of(&macro_items);
        self.with_frame(at, |frame| frame.sight_mut().macros = macros);

        let heads: Vec<(GlobHead, Head)> = unfollowed_globs
            .into_iter()
            .map(|glob| {
                let head = self.name_at_settling(
                    glob.first_segment(),
                    glob.leading_colon,
                    Position::UseLine,
                    &named,
                );
                (glob, head)
            })
            .collect();
        let globs = glob_cover_of(&heads, &enums, &macro_items);
        self.with_frame(at, |frame| frame.sight_mut().globs = globs);

        let bindings: Vec<(String, Binding)> = pending
            .into_iter()
            .map(|(name, claim)| (name, self.bind_pending(claim, &named)))
            .collect();
        self.with_frame(at, |frame| frame.names_mut().extend(bindings));
    }

    /// The import a `use` leaf kept as written is, with what its head names.
    fn bind_pending(&self, claim: PendingUse, named: &PendingNames) -> Binding {
        let head = self.name_at_settling(
            first_segment(&claim.target),
            claim.leading_colon,
            Position::UseLine,
            named,
        );
        let target = TargetPath::with_head(claim.target, head);
        Binding::Import {
            decided: Checked::line(claim.leaf_path, &target),
            target,
        }
    }

    /// Changes the frame at `at`, if the stack still has it.
    fn with_frame(&mut self, at: Mark, change: impl FnOnce(&mut Frame)) {
        if let Some(frame) = self.frames.get_mut(at.0) {
            change(frame);
        }
    }

    fn push(&mut self, frame: Frame) -> Mark {
        let mark = Mark(self.frames.len());
        self.frames.push(frame);
        mark
    }

    fn push_if_any(&mut self, names: HashMap<String, Binding>) -> Mark {
        if names.is_empty() {
            return Mark(self.frames.len());
        }
        self.push(Frame::Inner(InnerFrame {
            names,
            sight: Sight::complete(),
        }))
    }
}

/// Looks `name` up among the names of one frame. An import of the name itself
/// is passed over when `pass` says so, and kept in `trail`.
fn look_in<'a>(
    names: &'a HashMap<String, Binding>,
    name: &str,
    pass: Pass,
    trail: &mut Trail<'a>,
) -> Option<Found<'a>> {
    let binding = names.get(name)?;
    let found = Found {
        binding,
        up: 0,
        through: Checked::default(),
    };
    if pass == Pass::SelfNamed && binding.names_itself(name) {
        if trail.passed.is_none() {
            trail.passed = Some(found);
        }
        return None;
    }
    Some(found)
}

/// What the item macros of a frame hide: the one rule for it. It needs no name
/// lookup, so `settle` runs it first.
///
/// - a macro whose name starts with `include` (`include!`, `include_proto!`,
///   `tonic::include_proto!`) has its content outside its tokens: `Opaque`
/// - any other hides the names in its tokens that appear other than as the
///   start (or the middle) of a path, so `cfg_if! { .. mod sys; }` hides `sys`
///   and `lazy_static! { static ref P: app_infra::Pool = .. }` does not hide
///   `app_infra`
fn macro_cover_of(macro_items: &[MacroItem]) -> MacroCover {
    if macro_items
        .iter()
        .any(|item| item.name.starts_with(OPAQUE_MACRO_PREFIX))
    {
        return MacroCover::Opaque;
    }
    let hidden: BTreeSet<String> = macro_items
        .iter()
        .flat_map(|item| item.defines.iter().cloned())
        .collect();
    if hidden.is_empty() {
        MacroCover::Complete
    } else {
        MacroCover::Hides(hidden)
    }
}

/// The prefix of the name of a macro whose content is not in its tokens (the
/// one place it is written).
const OPAQUE_MACRO_PREFIX: &str = "include";

/// What the globs a frame does not follow hide: the one rule for it. `heads` are
/// the glob heads `settle` decided with `name_at_settling` after
/// `macro_cover_of` ran, which this rule does not decide again.
///
/// The frame is `Hidden` when a glob counts, or when an item macro has a glob
/// inside (its head cannot be looked up: `syn` does not parse the inside of a
/// macro). A glob counts unless it is of
///
/// - a crate of the extern prelude (`use std::io::prelude::*;`): the names of
///   an external crate are not the names of a package of the project
/// - the variants of an enum of the same frame (`enum Kind { A } use Kind::*;`):
///   a variant has no path of its own that goes on
fn glob_cover_of(
    heads: &[(GlobHead, Head)],
    enums: &BTreeSet<String>,
    macro_items: &[MacroItem],
) -> GlobCover {
    let counted = heads
        .iter()
        .any(|(glob, head)| glob_counts(glob, *head, enums));
    let inside_macro = macro_items.iter().any(|item| item.has_glob);
    if counted || inside_macro {
        GlobCover::Hidden
    } else {
        GlobCover::Complete
    }
}

/// Whether a glob that is not followed hides names (see [`glob_cover_of`]).
fn glob_counts(glob: &GlobHead, head: Head, enums: &BTreeSet<String>) -> bool {
    match head {
        Head::Extern => false,
        Head::Bound => !glob.variants_of().is_some_and(|name| enums.contains(name)),
        Head::Anchored | Head::Unseen(_) => true,
    }
}

/// What hides `name`, among the sights of the frames a lookup went through, if
/// anything does: the first of an `include`-like macro, an item macro that
/// names it, and a glob that is not followed. `None` means that nothing does.
fn hidden_by(sights: &[&Sight], name: &str, position: Position) -> Option<HiddenBy> {
    if sights
        .iter()
        .any(|sight| sight.macros == MacroCover::Opaque)
    {
        Some(HiddenBy::Include)
    } else if sights
        .iter()
        .any(|sight| matches!(&sight.macros, MacroCover::Hides(names) if names.contains(name)))
    {
        Some(HiddenBy::Macro)
    } else if position.glob_hides() && sights.iter().any(|sight| sight.globs == GlobCover::Hidden) {
        Some(HiddenBy::Glob)
    } else {
        None
    }
}

/// Whether `name` is `crate`, `self` or `super`, which name a module of the
/// package.
fn is_path_keyword(name: &str) -> bool {
    matches!(name, "crate" | "self" | "super")
}

/// The first segment of a `::` separated path.
fn first_segment(path: &str) -> &str {
    path.split("::").next().unwrap_or(path)
}

/// A `use` leaf kept as written, as a claim for `settle` to give a head.
fn pending_claim(leaf: &ResolvedUse, binding: &UseBinding, leading_colon: bool) -> Claim {
    Claim::Pending(PendingUse {
        leaf_path: leaf.path.clone(),
        target: binding.target.clone(),
        leading_colon,
    })
}

fn declare(claims: &mut HashMap<String, Claim>, ident: &syn::Ident) {
    claims.insert(ident.to_string(), Claim::Bound(Binding::Local));
}

/// Splits the leading `super::` segments off a path: `super::super::a::b` is
/// two levels and `a::b`.
fn strip_supers(path: &str) -> (usize, &str) {
    let mut levels = 0;
    let mut rest = path;
    while let Some(after) = rest.strip_prefix("super::") {
        levels += 1;
        rest = after;
    }
    (levels, rest)
}

/// A relative path (`self::` / `super::`) of a module that is `levels` above
/// the module it is read in, as that module spells it. A path that is not
/// relative is the same from every module.
fn lift(path: &str, levels: usize) -> String {
    if levels == 0 || !is_relative_path(path) {
        return path.to_string();
    }
    let mut lifted = vec!["super"; levels].join("::");
    if let Some(tail) = path.strip_prefix("self") {
        // `self::X` is `X` of the module itself, `levels` modules up.
        lifted.push_str(tail);
    } else {
        lifted.push_str("::");
        lifted.push_str(path);
    }
    lifted
}

/// `base` followed by the identifiers of `rest`, `::` separated.
fn join<'a>(base: &str, rest: impl IntoIterator<Item = &'a syn::PathSegment>) -> String {
    let mut joined = base.to_string();
    for segment in rest {
        joined.push_str("::");
        joined.push_str(&segment.ident.to_string());
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(code: &str) -> Vec<syn::Item> {
        syn::parse_file(code).expect("test code should parse").items
    }

    fn stmts(code: &str) -> Vec<syn::Stmt> {
        let block: syn::Block = syn::parse_str(&format!("{{ {code} }}")).expect("block");
        block.stmts
    }

    fn path(code: &str) -> syn::Path {
        syn::parse_str(code).expect("test path should parse")
    }

    fn generics(code: &str) -> syn::Generics {
        let item: syn::ItemFn = syn::parse_str(&format!("fn f{code}() {{}}")).expect("fn");
        item.sig.generics
    }

    fn ty(code: &str) -> syn::Type {
        syn::parse_str(code).expect("test type should parse")
    }

    fn module(code: &str) -> UseBindings {
        let mut bindings = UseBindings::default();
        bindings.enter_module(&items(code));
        bindings
    }

    /// A file with `parent` at its top and a module with `child` entered in it.
    fn nested(parent: &str, child: &str) -> UseBindings {
        let mut bindings = module(parent);
        bindings.enter_module(&items(child));
        bindings
    }

    /// What the first segment of `path` names, when the path is a resolved
    /// target: a keyword is `Anchored`, any other name a crate. A test that
    /// needs another head says it.
    fn head_of(path: &str) -> Head {
        if is_path_keyword(first_segment(path)) {
            Head::Anchored
        } else {
            Head::Extern
        }
    }

    fn target(path: &str) -> TargetPath {
        TargetPath::with_head(path.to_string(), head_of(path))
    }

    /// A line `written`, that named the name `named`, `up` modules above.
    fn checked_line(written: &str, named: &str, up: usize) -> CheckedPath {
        CheckedPath {
            written: written.to_string(),
            named: named.to_string(),
            up,
            head: head_of(named),
        }
    }

    /// A line that is its own name, written in the module of the use.
    fn leaf(path: &str) -> CheckedPath {
        checked_line(path, path, 0)
    }

    /// A line that is its own name, written `up` modules above the use.
    fn leaf_up(path: &str, up: usize) -> CheckedPath {
        checked_line(path, path, up)
    }

    /// An import whose lines are `decided`.
    fn imported_lines(decided: Vec<CheckedPath>, full: &str) -> Resolution {
        Resolution::Imported {
            decided: Checked(decided),
            full: target(full),
        }
    }

    /// An import whose `use` leaf was checked as `decided`.
    fn imported(decided: &str, full: &str) -> Resolution {
        imported_lines(vec![leaf(decided)], full)
    }

    /// The `Self` of an `impl` for `target`, whose head is an import that
    /// made the same path: the `impl` line, then the line of the head.
    fn self_imported(target: &str, full: &str) -> Resolution {
        imported_lines(vec![leaf(target), leaf(target)], full)
    }

    /// A path that means what is written, whose head is a crate or a keyword.
    fn written(path: &str) -> Resolution {
        Resolution::Written(target(path))
    }

    /// A path that means what is written, with the head it was decided to
    /// have.
    fn written_as(path: &str, head: Head) -> Resolution {
        Resolution::Written(TargetPath::with_head(path.to_string(), head))
    }

    const GLOB_HIDDEN: Head = Head::Unseen(HiddenBy::Glob);

    // ── what is collected ──

    #[test]
    fn name_import_binds_the_name() {
        let b = module("use uuid::Uuid;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn rename_binds_the_alias_not_the_original() {
        let b = module("use uuid::Uuid as U;");
        assert_eq!(
            b.resolve(&path("U::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
        assert_eq!(b.resolve(&path("Uuid::new_v7")), written("Uuid::new_v7"));
    }

    #[test]
    fn self_in_a_group_binds_the_parent() {
        let b = module("use chrono::{self, Utc};");
        assert_eq!(
            b.resolve(&path("chrono::Utc")),
            imported_lines(
                vec![checked_line("chrono::self", "chrono", 0)],
                "chrono::Utc"
            )
        );
        assert_eq!(
            b.resolve(&path("Utc::now")),
            imported("chrono::Utc", "chrono::Utc::now")
        );
    }

    #[test]
    fn self_with_rename_binds_the_alias_to_the_parent() {
        let b = module("use chrono::{self as c};");
        assert_eq!(
            b.resolve(&path("c::Utc")),
            imported_lines(
                vec![checked_line("chrono::self", "chrono", 0)],
                "chrono::Utc"
            )
        );
    }

    #[test]
    fn nested_group_binds_each_leaf() {
        let b = module("use a::{b::{C, D as E}, F};");
        assert_eq!(b.resolve(&path("C::f")), imported("a::b::C", "a::b::C::f"));
        assert_eq!(b.resolve(&path("E::f")), imported("a::b::D", "a::b::D::f"));
        assert_eq!(b.resolve(&path("F::f")), imported("a::F", "a::F::f"));
    }

    #[test]
    fn glob_binds_nothing() {
        let b = module("use uuid::*;");
        assert_eq!(b.resolve(&path("Uuid::new_v7")), written("Uuid::new_v7"));
    }

    #[test]
    fn underscore_rename_binds_nothing() {
        let b = module("use uuid::Uuid as _;");
        assert_eq!(b.resolve(&path("Uuid::new_v7")), written("Uuid::new_v7"));
        assert!(matches!(&b.frames[0], Frame::Module(m) if m.names.is_empty()));
    }

    #[test]
    fn extern_crate_binds_the_crate_or_its_alias() {
        let b = module("extern crate uuid;\nextern crate chrono as time;");
        let unchecked = |full: &str| imported_lines(vec![], full);
        assert_eq!(b.resolve(&path("uuid::Uuid")), unchecked("uuid::Uuid"));
        assert_eq!(b.resolve(&path("time::Utc")), unchecked("chrono::Utc"));
    }

    #[test]
    fn type_namespace_items_are_local() {
        let b = module("struct S; enum E {} union U { a: u8 } trait T {} type A = u8; mod m {}");
        for name in ["S", "E", "U", "T", "A", "m"] {
            assert_eq!(
                b.resolve(&path(&format!("{name}::f"))),
                Resolution::Local,
                "{name}"
            );
        }
    }

    #[test]
    fn value_namespace_items_neither_bind_nor_hide() {
        let b = module("use uuid::Uuid;\nfn Uuid() {}\nconst Uuid: u8 = 0;\nstatic Uuid2: u8 = 0;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
        assert_eq!(b.resolve(&path("Uuid2::f")), written("Uuid2::f"));
    }

    #[test]
    fn local_item_wins_over_an_import_whatever_the_order() {
        for code in ["use a::Foo;\nstruct Foo;", "struct Foo;\nuse a::Foo;"] {
            let b = module(code);
            assert_eq!(b.resolve(&path("Foo::f")), Resolution::Local, "{code}");
        }
    }

    #[test]
    fn names_are_collected_before_use_so_order_does_not_matter() {
        let b = module("fn f() {}\nuse uuid::Uuid;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    // ── what resolve refuses ──

    #[test]
    fn unresolvable_heads_are_written() {
        let b = module("use uuid::Uuid;\nuse crate::Foo;\nuse super::Bar;");
        let cases = [
            // One segment: nothing to follow, but the head is bound.
            ("Uuid", written_as("Uuid", Head::Bound)),
            ("::Uuid::new_v7", written_as("Uuid::new_v7", Head::Extern)),
            (
                "crate::Uuid::new_v7",
                written_as("crate::Uuid::new_v7", Head::Anchored),
            ),
            (
                "self::Uuid::new_v7",
                written_as("self::Uuid::new_v7", Head::Anchored),
            ),
            (
                "super::Uuid::new_v7",
                written_as("super::Uuid::new_v7", Head::Anchored),
            ),
            (
                "other::Uuid::new_v7",
                written_as("other::Uuid::new_v7", Head::Extern),
            ),
        ];
        for (p, expected) in cases {
            assert_eq!(b.resolve(&path(p)), expected, "{p}");
        }
    }

    #[test]
    fn crate_self_super_targets_stay_as_written() {
        let b = module("use crate::infra::Db;\nuse super::Helper;");
        assert_eq!(
            b.resolve(&path("Db::new")),
            imported("crate::infra::Db", "crate::infra::Db::new")
        );
        assert_eq!(
            b.resolve(&path("Helper::new")),
            imported("super::Helper", "super::Helper::new")
        );
    }

    #[test]
    fn generic_arguments_are_not_part_of_the_full_path() {
        let b = module("use uuid::Uuid;");
        assert_eq!(
            b.resolve(&path("Uuid::<u8>::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    // ── scopes ──

    #[test]
    fn module_does_not_inherit_the_enclosing_module() {
        let mut b = module("use uuid::Uuid;");
        let mark = b.enter_module(&items("fn f() {}"));
        assert_eq!(b.resolve(&path("Uuid::new_v7")), written("Uuid::new_v7"));
        b.exit(mark);
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn module_frame_is_a_wall_even_for_a_block_inside_it() {
        let mut b = module("use uuid::Uuid;");
        b.enter_module(&items("use chrono::Utc;"));
        b.enter_block(&stmts("struct S;"));
        assert_eq!(b.resolve(&path("Uuid::new_v7")), written("Uuid::new_v7"));
        assert_eq!(
            b.resolve(&path("Utc::now")),
            imported("chrono::Utc", "chrono::Utc::now")
        );
    }

    #[test]
    fn block_inherits_and_its_items_hide_outer_imports() {
        let mut b = module("use uuid::Uuid;\nuse chrono::Utc;");
        let mark = b.enter_block(&stmts("struct Uuid;"));
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Local);
        assert_eq!(
            b.resolve(&path("Utc::now")),
            imported("chrono::Utc", "chrono::Utc::now")
        );
        b.exit(mark);
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn block_collects_use_items() {
        let mut b = UseBindings::default();
        b.enter_module(&items(""));
        b.enter_block(&stmts("use uuid::Uuid; let _ = 1;"));
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn block_fn_and_const_do_not_hide() {
        let mut b = module("use uuid::Uuid;");
        b.enter_block(&stmts("const Uuid: u8 = 0; fn Uuid() {}"));
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn block_and_generics_without_names_make_no_frame() {
        let mut b = module("");
        let before = b.frames.len();
        let m1 = b.enter_block(&stmts("let x = 1; fn f() {} const C: u8 = 0;"));
        let m2 = b.enter_generics(&generics("<'a, const N: usize>"));
        let m3 = b.enter_generics(&generics(""));
        assert_eq!(b.frames.len(), before);
        b.exit(m3);
        b.exit(m2);
        b.exit(m1);
        assert_eq!(b.frames.len(), before);
    }

    #[test]
    fn type_parameter_hides_an_import() {
        let mut b = module("use uuid::Uuid;");
        let mark = b.enter_generics(&generics("<Uuid: Tr, 'a, const N: usize>"));
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Local);
        b.exit(mark);
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn exit_leaves_every_frame_entered_since_the_mark() {
        let mut b = module("");
        let before = b.frames.len();
        let mark = b.enter_generics(&generics("<T>"));
        b.enter_self(&ty("Foo"));
        b.enter_block(&stmts("struct S;"));
        assert_eq!(b.frames.len(), before + 3);
        b.exit(mark);
        assert_eq!(b.frames.len(), before);
    }

    // ── Self ──

    #[test]
    fn self_follows_an_imported_self_type() {
        let mut b = module("use uuid::Uuid;");
        b.enter_self(&ty("Uuid"));
        assert_eq!(
            b.resolve(&path("Self::new_v7")),
            self_imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn self_follows_a_multi_segment_self_type_with_an_imported_head() {
        let mut b = module("use uuid::fmt;");
        b.enter_self(&ty("fmt::Hyphenated"));
        assert_eq!(
            b.resolve(&path("Self::f")),
            self_imported("uuid::fmt::Hyphenated", "uuid::fmt::Hyphenated::f")
        );
    }

    #[test]
    fn self_keeps_the_written_path_when_the_head_is_unbound() {
        let mut b = module("");
        b.enter_self(&ty("uuid::Uuid"));
        assert_eq!(
            b.resolve(&path("Self::new_v7")),
            imported("uuid::Uuid", "uuid::Uuid::new_v7")
        );
    }

    #[test]
    fn self_is_local_for_a_local_head_or_a_non_path_type() {
        for self_ty in [
            "Foo",
            "Foo<u8>",
            "&Foo",
            "(u8, u8)",
            "[u8; 2]",
            "<Foo as Tr>::Out",
        ] {
            let mut b = module("struct Foo;");
            b.enter_self(&ty(self_ty));
            assert_eq!(b.resolve(&path("Self::f")), Resolution::Local, "{self_ty}");
        }
    }

    #[test]
    fn self_is_local_for_a_type_parameter() {
        let mut b = module("use uuid::T;");
        b.enter_generics(&generics("<T>"));
        b.enter_self(&ty("T"));
        assert_eq!(b.resolve(&path("Self::f")), Resolution::Local);
    }

    #[test]
    fn hide_self_hides_the_self_of_an_enclosing_impl() {
        let mut b = module("use uuid::Uuid;");
        b.enter_self(&ty("Uuid"));
        let mark = b.hide_self();
        assert_eq!(b.resolve(&path("Self::f")), Resolution::Local);
        b.exit(mark);
        assert_eq!(
            b.resolve(&path("Self::f")),
            self_imported("uuid::Uuid", "uuid::Uuid::f")
        );
    }

    #[test]
    fn self_ignores_generic_arguments() {
        let mut b = module("use uuid::Uuid;");
        b.enter_self(&ty("Uuid<u8>"));
        assert_eq!(
            b.resolve(&path("Self::f")),
            self_imported("uuid::Uuid", "uuid::Uuid::f")
        );
    }

    #[test]
    fn self_checked_continues_the_head_lines_with_the_rest() {
        // (head code, self type, the lines of `Self`, its path)
        let rows: [(&str, &str, Vec<CheckedPath>, &str); 7] = [
            (
                "use uuid::Uuid;",
                "Uuid",
                vec![leaf("uuid::Uuid"), leaf("uuid::Uuid")],
                "uuid::Uuid",
            ),
            // `uuid::fmt` is not one of the lines: it never named the self type.
            (
                "use uuid::fmt;",
                "fmt::Hyphenated",
                vec![leaf("uuid::fmt::Hyphenated"), leaf("uuid::fmt::Hyphenated")],
                "uuid::fmt::Hyphenated",
            ),
            (
                "use uuid::Uuid as U;",
                "U",
                vec![leaf("uuid::Uuid"), leaf("uuid::Uuid")],
                "uuid::Uuid",
            ),
            // The line of `{self}` names `chrono`, so the rest goes on from
            // that and not from `chrono::self`.
            (
                "use chrono::{self};",
                "chrono::Utc",
                vec![leaf("chrono::Utc"), leaf("chrono::Utc")],
                "chrono::Utc",
            ),
            // No line checked an `extern crate`, so none goes on.
            (
                "extern crate uuid as id;",
                "id::Uuid",
                vec![leaf("uuid::Uuid")],
                "uuid::Uuid",
            ),
            ("", "uuid::Uuid", vec![leaf("uuid::Uuid")], "uuid::Uuid"),
            ("", "::uuid::Uuid", vec![leaf("uuid::Uuid")], "uuid::Uuid"),
        ];
        for (head, self_ty, lines, target) in rows {
            let mut b = module(head);
            b.enter_self(&ty(self_ty));
            assert_eq!(
                b.resolve(&path("Self::f")),
                imported_lines(lines, &format!("{target}::f")),
                "{head} / {self_ty}"
            );
        }
    }

    // ── `use super::X;` and `use super::*;` ──

    #[test]
    fn super_name_binds_what_the_parent_binds() {
        let b = nested("use uuid::Uuid;", "use super::Uuid;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![leaf("super::Uuid"), leaf_up("uuid::Uuid", 1)],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn super_glob_sees_the_parents_names_including_private_imports() {
        let b = nested("use uuid::Uuid;", "use super::*;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![
                    checked_line("super::*", "super::Uuid", 0),
                    leaf_up("uuid::Uuid", 1)
                ],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn own_item_and_named_import_hide_the_super_glob() {
        let parent = "use uuid::Uuid;";

        let own_item = nested(parent, "use super::*;\nstruct Uuid;");
        assert_eq!(own_item.resolve(&path("Uuid::new_v7")), Resolution::Local);

        let named = nested(parent, "use super::*;\nuse other::Uuid;");
        assert_eq!(
            named.resolve(&path("Uuid::new_v7")),
            imported("other::Uuid", "other::Uuid::new_v7")
        );

        // A `fn Uuid` is in the value namespace: it does not hide the type.
        let value = nested(parent, "use super::*;\nfn Uuid() {}");
        assert_eq!(
            value.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![
                    checked_line("super::*", "super::Uuid", 0),
                    leaf_up("uuid::Uuid", 1)
                ],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn super_super_climbs_two_modules() {
        let mut b = nested("use uuid::Uuid;", "");
        b.enter_module(&items("use super::super::Uuid;"));
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![leaf("super::super::Uuid"), leaf_up("uuid::Uuid", 2)],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn super_that_leaves_the_file_stays_as_written() {
        // The parent of the file is another file, whatever it binds.
        let b = nested("use uuid::Uuid;", "use super::super::Uuid;");
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported("super::super::Uuid", "super::super::Uuid::new_v7")
        );

        let top = module("use super::Uuid;");
        assert_eq!(
            top.resolve(&path("Uuid::new_v7")),
            imported("super::Uuid", "super::Uuid::new_v7")
        );
    }

    #[test]
    fn relative_target_of_the_parent_is_lifted() {
        let b = nested("use super::Helper;", "use super::Helper;");
        let resolved = b.resolve(&path("Helper::new"));
        assert_eq!(
            resolved,
            imported_lines(
                vec![leaf("super::Helper"), leaf_up("super::Helper", 1)],
                "super::super::Helper::new"
            )
        );

        let Resolution::Imported { decided, .. } = resolved else {
            panic!("expected an import");
        };
        let seen_here: Vec<String> = decided
            .iter()
            .map(|line| line.as_seen_here().into_owned())
            .collect();
        assert_eq!(seen_here, ["super::Helper", "super::super::Helper"]);
    }

    #[test]
    fn super_to_a_parent_item_or_mod_stays_the_relative_path() {
        let item = nested("struct Item;", "use super::Item;");
        assert_eq!(
            item.resolve(&path("Item::f")),
            imported("super::Item", "super::Item::f")
        );

        let in_a_mod = nested("mod m {}", "use super::m::X;");
        assert_eq!(
            in_a_mod.resolve(&path("X::f")),
            imported("super::m::X", "super::m::X::f")
        );
    }

    #[test]
    fn super_to_a_name_the_parent_does_not_bind_stays_as_written() {
        for parent in ["use uuid::Uuid;", "fn Other() {}"] {
            let b = nested(parent, "use super::Other;");
            assert_eq!(
                b.resolve(&path("Other::f")),
                imported("super::Other", "super::Other::f"),
                "{parent}"
            );
        }
    }

    #[test]
    fn rename_and_group_self_through_super() {
        let parent = "use uuid::Uuid;\nuse crate::infra;";

        let renamed = nested(parent, "use super::Uuid as U;");
        assert_eq!(
            renamed.resolve(&path("U::new_v7")),
            imported_lines(
                vec![leaf("super::Uuid"), leaf_up("uuid::Uuid", 1)],
                "uuid::Uuid::new_v7"
            )
        );

        let group_self = nested(parent, "use super::infra::{self};");
        assert_eq!(
            group_self.resolve(&path("infra::db::connect")),
            imported_lines(
                vec![
                    checked_line("super::infra::self", "super::infra", 0),
                    leaf_up("crate::infra", 1)
                ],
                "crate::infra::db::connect"
            )
        );
    }

    #[test]
    fn self_of_an_impl_sees_a_name_from_the_super_glob() {
        // A glob and a `use super::Uuid;` give `Self` the same lines: the
        // `impl` line, then the line of its head and the line behind that.
        for child in ["use super::*;", "use super::Uuid;"] {
            let mut b = nested("use uuid::Uuid;", child);
            b.enter_self(&ty("Uuid"));
            assert_eq!(
                b.resolve(&path("Self::new_v7")),
                imported_lines(
                    vec![
                        leaf("uuid::Uuid"),
                        leaf("super::Uuid"),
                        leaf_up("uuid::Uuid", 1)
                    ],
                    "uuid::Uuid::new_v7"
                ),
                "{child}"
            );
        }
    }

    #[test]
    fn extern_crate_of_the_parent_through_super_adds_no_checked_line() {
        let named = nested("extern crate uuid;", "use super::uuid;");
        assert_eq!(
            named.resolve(&path("uuid::Uuid")),
            imported("super::uuid", "uuid::Uuid")
        );

        let glob = nested("extern crate uuid;", "use super::*;");
        assert_eq!(
            glob.resolve(&path("uuid::Uuid")),
            imported_lines(
                vec![checked_line("super::*", "super::uuid", 0)],
                "uuid::Uuid"
            )
        );
    }

    #[test]
    fn block_use_super_resolves_but_block_glob_does_not() {
        let up_one = imported_lines(
            vec![leaf("super::Uuid"), leaf_up("uuid::Uuid", 1)],
            "uuid::Uuid::new_v7",
        );

        let mut named = nested("use uuid::Uuid;", "");
        named.enter_block(&stmts("use super::Uuid;"));
        assert_eq!(named.resolve(&path("Uuid::new_v7")), up_one);

        // The glob of a block is not followed, and it could bring any name.
        let mut glob = nested("use uuid::Uuid;", "");
        glob.enter_block(&stmts("use super::*;"));
        assert_eq!(
            glob.resolve(&path("Uuid::new_v7")),
            written_as("Uuid::new_v7", GLOB_HIDDEN)
        );

        // A block of the file itself: its `super` is outside the file.
        let mut top = module("use uuid::Uuid;");
        top.enter_block(&stmts("use super::Uuid;"));
        assert_eq!(
            top.resolve(&path("Uuid::new_v7")),
            imported("super::Uuid", "super::Uuid::new_v7")
        );
    }

    #[test]
    fn mod_in_a_fn_body_super_skips_the_block() {
        let mut b = module("use uuid::Uuid;");
        b.enter_generics(&generics("<T>"));
        b.enter_block(&stmts("struct Uuid;"));
        b.enter_module(&items("use super::Uuid;"));
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![leaf("super::Uuid"), leaf_up("uuid::Uuid", 1)],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn glob_of_a_glob_chains_and_lifts_by_each_level() {
        let mut b = nested("use uuid::Uuid;", "use super::*;");
        b.enter_module(&items("use super::*;"));
        assert_eq!(
            b.resolve(&path("Uuid::new_v7")),
            imported_lines(
                vec![
                    checked_line("super::*", "super::Uuid", 0),
                    checked_line("super::*", "super::Uuid", 1),
                    leaf_up("uuid::Uuid", 2),
                ],
                "uuid::Uuid::new_v7"
            )
        );
    }

    #[test]
    fn parent_local_seen_through_the_glob_is_the_relative_path() {
        let b = nested("mod infra { pub mod db {} }", "use super::*;");
        assert_eq!(
            b.resolve(&path("infra::db::connect")),
            imported_lines(
                vec![checked_line("super::*", "super::infra", 0)],
                "super::infra::db::connect"
            )
        );
    }

    #[test]
    fn lift_moves_a_relative_path_and_leaves_the_rest() {
        let cases = [
            ("self::X", 0, "self::X"),
            ("self::X", 1, "super::X"),
            ("self::X", 2, "super::super::X"),
            ("super::X", 0, "super::X"),
            ("super::X", 1, "super::super::X"),
            ("self", 1, "super"),
            ("super", 1, "super::super"),
            ("crate::X", 1, "crate::X"),
            ("uuid::X", 2, "uuid::X"),
        ];
        for (path, levels, expected) in cases {
            assert_eq!(lift(path, levels), expected, "{path} by {levels}");
        }
    }

    #[test]
    fn module_above_counts_module_frames_only() {
        // frames: 0 module, 1 block, 2 module, 3 generics
        let mut b = module("");
        b.enter_block(&stmts("struct S;"));
        b.enter_module(&items(""));
        b.enter_generics(&generics("<T>"));

        let module_origin = b.origin_for_module();
        assert_eq!(
            b.module_above(&module_origin, 1),
            Above::InFile(ModuleAt(2))
        );
        assert_eq!(
            b.module_above(&module_origin, 2),
            Above::InFile(ModuleAt(0))
        );
        assert_eq!(b.module_above(&module_origin, 3), Above::OutsideFile);

        // A block is part of the innermost module, so its `super` is one up.
        let block_origin = b.origin_for_block();
        assert_eq!(b.module_above(&block_origin, 1), Above::InFile(ModuleAt(0)));
        assert_eq!(b.module_above(&block_origin, 2), Above::OutsideFile);
    }

    // ── what the first segment of a path names ──

    fn head_at(b: &UseBindings, name: &str) -> Head {
        b.name_at(name, false, Position::Path).head()
    }

    /// The sight of the module frame at `at`.
    fn sight_of(b: &UseBindings, at: usize) -> Sight {
        match &b.frames[at] {
            Frame::Module(module) => module.sight.clone(),
            Frame::Inner(inner) => inner.sight.clone(),
        }
    }

    #[test]
    fn a_name_nothing_binds_is_extern() {
        let b = module("");
        assert_eq!(head_at(&b, "app_infra"), Head::Extern);
        assert_eq!(
            b.resolve(&path("app_infra::db::connect")),
            written_as("app_infra::db::connect", Head::Extern)
        );
    }

    #[test]
    fn an_item_of_the_file_is_bound() {
        let b = module("mod db;");
        assert_eq!(head_at(&b, "db"), Head::Bound);
        assert_eq!(b.resolve(&path("db::connect")), Resolution::Local);
    }

    #[test]
    fn an_item_of_the_parent_taken_with_a_glob_is_bound_and_relative() {
        let b = nested("mod db;", "use super::*;");
        assert_eq!(head_at(&b, "db"), Head::Bound);
        assert_eq!(
            b.resolve(&path("db::connect")),
            imported_lines(
                vec![checked_line("super::*", "super::db", 0)],
                "super::db::connect"
            )
        );
    }

    #[test]
    fn a_glob_of_the_crates_own_modules_hides_the_names_it_could_bring() {
        let b = module("use crate::helpers::*;");
        assert_eq!(head_at(&b, "app_infra"), GLOB_HIDDEN);
        assert_eq!(
            b.resolve(&path("app_infra::db::connect")),
            written_as("app_infra::db::connect", GLOB_HIDDEN)
        );
    }

    #[test]
    fn what_the_walk_cannot_see_hides_and_what_it_can_see_through_does_not() {
        // A `use super::*;` that leaves the file brings names of another file.
        assert_eq!(head_at(&module("use super::*;"), "x"), GLOB_HIDDEN);
        // So does a block's, which is not followed.
        let mut in_block = module("");
        in_block.enter_block(&stmts("use super::*;"));
        assert_eq!(head_at(&in_block, "x"), GLOB_HIDDEN);
        // An `include!` has its content outside its tokens.
        assert_eq!(
            head_at(&module("include!(\"gen.rs\");"), "x"),
            Head::Unseen(HiddenBy::Include)
        );

        // A statement macro and a `macro_rules!` definition hide nothing.
        let mut statement = module("");
        statement.enter_block(&stmts("println!(\"x\");"));
        assert_eq!(head_at(&statement, "x"), Head::Extern);
        assert_eq!(head_at(&module("macro_rules! m {}"), "x"), Head::Extern);
    }

    #[test]
    fn a_block_with_only_a_glob_still_makes_a_frame() {
        let mut b = module("");
        let before = b.frames.len();
        b.enter_block(&stmts("use crate::x::*;"));

        assert_eq!(b.frames.len(), before + 1);
        assert_eq!(head_at(&b, "app_infra"), GLOB_HIDDEN);
    }

    #[test]
    fn a_glob_of_the_parent_that_hides_hides_for_the_child() {
        let b = nested("use crate::util::*;", "use super::*;");
        assert_eq!(head_at(&b, "app_infra"), GLOB_HIDDEN);
    }

    #[test]
    fn a_group_self_import_is_passed_over_when_the_head_is_judged() {
        let b = module("use app_infra::{self, db};");

        assert_eq!(head_at(&b, "app_infra"), Head::Extern);
        assert!(matches!(
            b.name_at("app_infra", false, Position::Path),
            NameAt::Free {
                head: FreeHead::Extern,
                self_import: Some(_)
            }
        ));
        assert_eq!(head_at(&b, "db"), Head::Bound);
    }

    #[test]
    fn an_import_binds_and_its_target_keeps_the_head_it_had() {
        let b = module("use crate::infra;");
        assert_eq!(head_at(&b, "infra"), Head::Bound);

        let b = module("use app_infra as infra;");
        assert_eq!(head_at(&b, "infra"), Head::Bound);
        assert_eq!(
            b.resolve(&path("infra::db::connect")),
            imported("app_infra", "app_infra::db::connect")
        );
    }

    /// A glob of the crate's own modules does not hide the head of a `use` line
    /// (the second row).
    #[test]
    fn a_use_line_and_the_line_it_checked_have_the_same_head() {
        for (code, head) in [
            ("use app_infra::db;", Head::Extern),
            ("use crate::helpers::*;\nuse app_infra::db;", Head::Extern),
            ("mod app_infra;\nuse app_infra::db;", Head::Bound),
            ("use crate::db;", Head::Anchored),
        ] {
            let b = module(code);
            let Resolution::Imported { decided, .. } = b.resolve(&path("db::connect")) else {
                panic!("expected an import: {code}");
            };
            let lines: Vec<&CheckedPath> = decided.iter().collect();
            let leaf_path = lines[0].as_written();

            assert_eq!(lines[0].target_here().head(), head, "{code}");
            assert_eq!(b.use_line(false, leaf_path).head(), head, "{code}");
        }
    }

    #[test]
    fn what_is_found_is_what_the_lookup_found_whatever_hides() {
        let b = module("use crate::p::*;\nstruct Foo;\nuse uuid::Uuid;");

        let at = b.name_at("Foo", false, Position::Path);
        assert!(matches!(&at, NameAt::Bound(found) if *found.binding == Binding::Local));
        let at = b.name_at("Uuid", false, Position::Path);
        assert!(matches!(
            &at,
            NameAt::Bound(found) if matches!(found.binding, Binding::Import { .. })
        ));
    }

    #[test]
    fn an_import_of_the_name_itself_is_followed_as_before() {
        let b = module("use app_infra;");

        assert!(matches!(
            b.name_at("app_infra", false, Position::Path),
            NameAt::Free {
                head: FreeHead::Extern,
                self_import: Some(_)
            }
        ));
        assert_eq!(
            b.resolve(&path("app_infra::db::x")),
            imported("app_infra", "app_infra::db::x")
        );
    }

    /// An import of the name itself in a block, over another binding of the
    /// name further out, is still the first binding of the name: the head is
    /// `Bound` and `resolve` follows the block's import (the path `x`), as
    /// before heads were told apart.
    #[test]
    fn import_of_the_name_itself_over_an_outer_binding_is_the_first_binding() {
        let mut b = module("use crate::a::x;");
        b.enter_block(&stmts("use x;"));

        assert_eq!(head_at(&b, "x"), Head::Bound);
        assert_eq!(
            b.resolve(&path("x::f")),
            Resolution::Imported {
                decided: Checked(vec![CheckedPath {
                    written: "x".to_string(),
                    named: "x".to_string(),
                    up: 0,
                    head: Head::Bound,
                }]),
                full: TargetPath::with_head("x::f".to_string(), Head::Bound),
            }
        );
    }

    #[test]
    fn a_name_that_is_hidden_says_what_hides_it() {
        let why_hidden = |code: &str, name: &str| {
            let b = module(code);
            match b.name_at(name, false, Position::Path) {
                NameAt::Free {
                    head: FreeHead::Unseen(by),
                    self_import: None,
                } => Some(by),
                _ => None,
            }
        };

        assert_eq!(
            why_hidden("include!(\"x.rs\");", "x"),
            Some(HiddenBy::Include)
        );
        assert_eq!(why_hidden("use crate::p::*;", "x"), Some(HiddenBy::Glob));
        let cfg_if = "cfg_if! { if #[cfg(unix)] { mod sys; } }";
        assert_eq!(why_hidden(cfg_if, "sys"), Some(HiddenBy::Macro));
        assert_eq!(why_hidden(cfg_if, "app_infra"), None);
    }

    #[test]
    fn a_leading_colon_is_always_a_crate() {
        let b = module("mod app_infra {}");

        assert_eq!(head_at(&b, "app_infra"), Head::Bound);
        assert_eq!(
            b.resolve(&path("::app_infra::db::connect")),
            written_as("app_infra::db::connect", Head::Extern)
        );
        assert!(matches!(
            b.name_at("app_infra", true, Position::Path),
            NameAt::Free {
                head: FreeHead::Extern,
                self_import: None
            }
        ));
    }

    #[test]
    fn a_name_the_child_takes_keeps_the_head_of_the_parents_import() {
        let b = nested(
            "use app_infra as infra;",
            "use super::infra;\nmod app_infra {}",
        );

        assert_eq!(
            b.resolve(&path("infra::db::connect")),
            imported_lines(
                vec![leaf("super::infra"), leaf_up("app_infra", 1)],
                "app_infra::db::connect"
            )
        );
    }

    #[test]
    fn extern_crate_is_a_crate_and_extern_crate_self_is_the_crate_root() {
        let b = module("extern crate app_infra as infra;\nextern crate self as me;");

        assert_eq!(
            b.resolve(&path("infra::db::connect")),
            imported_lines(vec![], "app_infra::db::connect")
        );
        let Resolution::Imported { full, .. } = b.resolve(&path("me::db::connect")) else {
            panic!("expected an import");
        };
        assert_eq!(full.path(), "crate::db::connect");
        assert_eq!(full.head(), Head::Anchored);
    }

    #[test]
    fn self_of_an_impl_for_a_path_that_starts_with_a_crate_is_that_crate() {
        for self_ty in ["app_infra::Pool", "::app_infra::Pool"] {
            let mut b = module("");
            b.enter_self(&ty(self_ty));
            assert_eq!(
                b.resolve(&path("Self::new")),
                imported("app_infra::Pool", "app_infra::Pool::new"),
                "{self_ty}"
            );
        }
    }

    #[test]
    fn the_first_import_of_a_name_stands_and_an_item_beats_both() {
        let first_crate = module("use crate::a::x;\nuse super::x;");
        assert_eq!(
            first_crate.resolve(&path("x::f")),
            imported("crate::a::x", "crate::a::x::f")
        );

        let first_super = module("use super::x;\nuse crate::a::x;");
        assert_eq!(
            first_super.resolve(&path("x::f")),
            imported("super::x", "super::x::f")
        );

        let item = module("struct x;\nuse crate::a::x;");
        assert_eq!(item.resolve(&path("x::f")), Resolution::Local);
    }

    #[test]
    fn only_the_globs_that_could_bring_the_crates_own_names_hide() {
        let glob_cover = |code: &str| sight_of(&module(code), 0).globs;

        for external in [
            "use std::io::prelude::*;",
            "use rayon::prelude::*;",
            "use ::proptest::prelude::*;",
        ] {
            assert_eq!(glob_cover(external), GlobCover::Complete, "{external}");
        }
        for own in [
            "use crate::prelude::*;",
            "mod helpers;\nuse helpers::*;",
            "use crate::m::Kind;\nuse Kind::*;",
            "use self::m::*;",
        ] {
            assert_eq!(glob_cover(own), GlobCover::Hidden, "{own}");
        }
        assert_eq!(
            glob_cover("enum Kind { A, B }\nuse Kind::*;"),
            GlobCover::Complete
        );
    }

    #[test]
    fn an_item_macro_hides_the_names_it_names_other_than_as_a_path_start() {
        let hides = |code: &str, name: &str| match sight_of(&module(code), 0).macros {
            MacroCover::Hides(names) => names.contains(name),
            MacroCover::Opaque | MacroCover::Complete => false,
        };

        let cfg_if = "cfg_if! { if #[cfg(unix)] { mod sys; } }";
        assert!(hides(cfg_if, "sys"));
        assert!(!hides(cfg_if, "app_infra"));

        let lazy = "lazy_static! { static ref POOL: app_infra::Pool = app_infra::Pool::new(); }";
        assert!(hides(lazy, "POOL"));
        assert!(!hides(lazy, "app_infra"));

        for opaque in ["include!(\"x.rs\");", "tonic::include_proto!(\"p\");"] {
            assert_eq!(
                sight_of(&module(opaque), 0).macros,
                MacroCover::Opaque,
                "{opaque}"
            );
        }
        assert_eq!(
            sight_of(&module("fn f() {}"), 0).macros,
            MacroCover::Complete
        );
    }

    fn macro_item(code: &str) -> MacroItem {
        match items(code).into_iter().next() {
            Some(syn::Item::Macro(m)) => MacroItem::of(&m.mac),
            _ => panic!("expected a macro item"),
        }
    }

    #[test]
    fn a_macro_item_records_what_its_tokens_name_and_whether_a_glob_is_in_them() {
        let item = macro_item("cfg_if! { if #[cfg(unix)] { mod imp; pub use self::imp::*; } }");

        assert_eq!(item.name, "cfg_if");
        assert!(item.defines.contains("imp"));
        assert!(!item.defines.contains("self"));
        assert!(item.has_glob);

        // Inside a nested group.
        let nested = macro_item("cfg_if! { if #[cfg(unix)] { { mod deep; } } }");
        assert!(nested.defines.contains("deep"));
        assert!(!nested.has_glob);
    }

    #[test]
    fn a_name_a_macro_hides_makes_a_glob_of_it_count() {
        let b = module("cfg_if! { if #[cfg(unix)] { mod helpers; } }\nuse helpers::*;");

        assert_eq!(sight_of(&b, 0).globs, GlobCover::Hidden);
        assert_eq!(
            head_at(&b, "helpers"),
            Head::Unseen(HiddenBy::Macro),
            "the glob head is not a name of the file"
        );
    }

    #[test]
    fn a_glob_head_is_judged_while_the_frames_own_glob_part_is_complete() {
        // `b` could come from the glob of `a`, but while the heads of the globs
        // are judged the frame shows its globs as complete: neither counts.
        let b = module("use a::*;\nuse b::*;");

        assert_eq!(sight_of(&b, 0).globs, GlobCover::Complete);
    }

    /// A glob of the crate's own modules hides the name a path in code starts
    /// with, and not the name a `use` line starts with.
    #[test]
    fn a_glob_hides_the_head_of_a_path_and_not_of_a_use_line() {
        let b = module("use crate::prelude::*;");

        assert_eq!(
            b.name_at("x", false, Position::UseLine).head(),
            Head::Extern
        );
        assert_eq!(b.name_at("x", false, Position::Path).head(), GLOB_HIDDEN);
    }

    /// The head of a path travels with it: appended, lifted and checked lines
    /// keep it.
    #[test]
    fn the_head_is_carried_by_the_path() {
        let target = TargetPath::with_head("app_infra::db".to_string(), Head::Extern);
        assert_eq!(target.appended("::Pool").head(), Head::Extern);
        assert_eq!(target.appended("::Pool").path(), "app_infra::db::Pool");

        let relative = TargetPath::relative("self::x".to_string());
        assert_eq!(relative.lifted(1).path(), "super::x");
        assert_eq!(relative.lifted(1).head(), Head::Anchored);

        let line = Checked::line("a::self".to_string(), &target);
        let lines: Vec<&CheckedPath> = line.iter().collect();
        assert_eq!(lines[0].target_here().head(), Head::Extern);
        assert_eq!(lines[0].target_here().path(), "a::self");
    }
}
