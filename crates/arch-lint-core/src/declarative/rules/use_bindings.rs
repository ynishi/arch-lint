//! Name bindings of one file: what the head of an inline path stands for.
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
//! What it does not follow, so that a name which depends on any of these
//! resolves to what is written, or to nothing:
//!
//! - glob imports other than `use super::*;` at the top of a module: a
//!   `use uuid::*;`, and a `use super::*;` inside a block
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
use std::collections::HashMap;

use super::{expand_use_tree, is_relative_path, ResolvedUse, UseBinding};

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
}

impl CheckedPath {
    /// The line as it is written, which is what a path pattern is matched
    /// against.
    pub(crate) fn as_written(&self) -> &str {
        &self.written
    }

    /// The line as seen from the module the name is used in: a `self::` /
    /// `super::` line is lifted by the modules between the two.
    pub(crate) fn as_seen_here(&self) -> Cow<'_, str> {
        if self.up == 0 {
            Cow::Borrowed(&self.written)
        } else {
            Cow::Owned(lift(&self.written, self.up))
        }
    }

    fn lifted(&self, levels: usize) -> Self {
        Self {
            written: self.written.clone(),
            named: self.named.clone(),
            up: self.up + levels,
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

    /// A line written in the module of the place of use.
    fn line(written: String, named: String) -> Self {
        Self(vec![CheckedPath {
            written,
            named,
            up: 0,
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
    Import { target: String, decided: Checked },
    /// An item of the type namespace declared in the scope, or a type
    /// parameter. It hides an import of the same name from outside.
    Local,
}

/// What the head of a path resolved to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Resolution {
    /// The head is bound by an import. `full` is its target followed by the
    /// remaining segments of the path (`uuid::Uuid::new_v7`), a `self::` /
    /// `super::` target relative to the module of the place of use; `decided`
    /// are the lines already checked where the name was bound.
    Imported { decided: Checked, full: String },
    /// The head is an item declared in the file, or a type parameter.
    Local,
    /// Nothing binds the head: an external crate, the prelude, a name from
    /// another file, or a path that does not start with a name.
    Unbound,
}

/// One scope. Only a module (or the file) can hold a glob: a glob in a block
/// is not followed.
enum Frame {
    Module(ModuleFrame),
    /// A block, a generic parameter list, the `Self` of an `impl`.
    Inner(InnerFrame),
}

/// A module (or the file): it does not see the names outside it.
struct ModuleFrame {
    names: HashMap<String, Binding>,
    /// The `use super::*;` lines, in the order they are written.
    globs: Vec<GlobSource>,
}

struct InnerFrame {
    names: HashMap<String, Binding>,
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
    Import { target: String, decided: Checked },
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
                target: lift(target, self.up),
                decided: self.through.clone().then(decided.lifted(self.up)),
            },
            Binding::Local if self.up == 0 => Seen::Local,
            Binding::Local => Seen::Import {
                target: lift(&format!("self::{name}"), self.up),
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
            lift(&format!("self::{name}"), glob.up),
        );
        Self {
            binding: self.binding,
            up: self.up + glob.up,
            through: line.then(self.through.lifted(glob.up)),
        }
    }
}

/// The names and globs of one module, or block, as it is entered.
struct Collected {
    names: HashMap<String, Binding>,
    globs: Vec<GlobSource>,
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
        let Collected { names, globs } = self.collect(&origin, items.iter());
        self.push(Frame::Module(ModuleFrame { names, globs }))
    }

    /// Enters a block: the items declared in it, on top of everything
    /// outside. No frame is made when the block declares nothing.
    pub(crate) fn enter_block(&mut self, stmts: &[syn::Stmt]) -> Mark {
        let origin = self.origin_for_block();
        let items = stmts.iter().filter_map(|stmt| match stmt {
            syn::Stmt::Item(item) => Some(item),
            _ => None,
        });
        // A glob in a block is dropped: a `use super::*;` there is not
        // followed, so the names it brings resolve as they did without it.
        let Collected { names, .. } = self.collect(&origin, items);
        self.push_if_any(names)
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
        }))
    }

    /// Enters a type item other than an `impl` (struct, enum, union, trait):
    /// `Self` inside it is that item, so it hides the `Self` of an enclosing
    /// `impl` (an item in a method body of `impl Tr for Uuid`).
    pub(crate) fn hide_self(&mut self) -> Mark {
        self.push(Frame::Inner(InnerFrame {
            names: HashMap::from([("Self".to_string(), Binding::Local)]),
        }))
    }

    /// Leaves the frames entered since `mark` was taken.
    pub(crate) fn exit(&mut self, mark: Mark) {
        self.frames.truncate(mark.0);
    }

    /// Resolves the head of `path`.
    ///
    /// A path of one segment, one with a leading `::`, and one that starts
    /// with `crate`, `self` or `super` are [`Resolution::Unbound`]. Any other
    /// head is looked up from the innermost frame outwards, stopping after
    /// the first module frame and the names its `use super::*;` lines bring.
    /// `Self` is looked up like any other name.
    pub(crate) fn resolve(&self, path: &syn::Path) -> Resolution {
        if path.segments.len() < 2 || path.leading_colon.is_some() {
            return Resolution::Unbound;
        }
        let head = path.segments[0].ident.to_string();
        if matches!(head.as_str(), "crate" | "self" | "super") {
            return Resolution::Unbound;
        }
        match self.lookup(&head).map(|found| found.seen_from_here(&head)) {
            Some(Seen::Import { target, decided }) => Resolution::Imported {
                decided,
                full: join(&target, path.segments.iter().skip(1)),
            },
            Some(Seen::Local) => Resolution::Local,
            None => Resolution::Unbound,
        }
    }

    /// Looks `name` up from the innermost frame outwards. A block is looked
    /// in and left; a module is looked in with its globs, and ends the
    /// lookup.
    fn lookup(&self, name: &str) -> Option<Found<'_>> {
        for (index, frame) in self.frames.iter().enumerate().rev() {
            match frame {
                Frame::Inner(inner) => {
                    if let Some(binding) = inner.names.get(name) {
                        return Some(Found {
                            binding,
                            up: 0,
                            through: Checked::default(),
                        });
                    }
                }
                Frame::Module(_) => return self.lookup_in_module(ModuleAt(index), name),
            }
        }
        None
    }

    /// Looks `name` up in one module: its own names first, then the names of
    /// its globs in the order they are written. That order is what makes an
    /// item or a named import hide a name a glob brings.
    fn lookup_in_module(&self, at: ModuleAt, name: &str) -> Option<Found<'_>> {
        let frame = self.module(at);
        if let Some(binding) = frame.names.get(name) {
            return Some(Found {
                binding,
                up: 0,
                through: Checked::default(),
            });
        }
        frame.globs.iter().find_map(|glob| {
            self.lookup_in_module(glob.module, name)
                .map(|found| found.through_glob(glob, name))
        })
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

    /// What a `use super^k::name::tail` leaf binds: what the parent binds for
    /// `name`, seen from the module that takes it, or the path as written
    /// when that is not in this file or the parent does not bind it.
    fn bind_super(
        &self,
        origin: &Origin,
        sup: &SuperTarget<'_>,
        leaf: &ResolvedUse,
        binding: &UseBinding,
    ) -> Binding {
        let Above::InFile(parent) = self.module_above(origin, sup.levels) else {
            return as_written(leaf, binding);
        };
        let Some(found) = self.lookup_in_module(parent, sup.name) else {
            return as_written(leaf, binding);
        };
        match found.started_below(sup.levels).seen_from_here(sup.name) {
            Seen::Import { target, decided } => Binding::Import {
                target: format!("{target}{}", sup.tail),
                decided: Checked::line(leaf.path.clone(), binding.target.clone()).then(decided),
            },
            // The lookup started `levels` (at least one) modules below the
            // parent, so a name of the parent is never a `Local` from here:
            // it is the relative path to it.
            Seen::Local => as_written(leaf, binding),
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

    /// Collects the type-namespace names and the `use super::*;` globs the
    /// items declare.
    fn collect<'i>(
        &self,
        origin: &Origin,
        items: impl Iterator<Item = &'i syn::Item>,
    ) -> Collected {
        let mut collected = Collected {
            names: HashMap::new(),
            globs: Vec::new(),
        };
        for item in items {
            self.collect_item(origin, &mut collected, item);
        }
        collected
    }

    fn collect_item(&self, origin: &Origin, collected: &mut Collected, item: &syn::Item) {
        match item {
            syn::Item::Use(u) => {
                for leaf in expand_use_tree(&u.tree, "") {
                    self.collect_leaf(origin, collected, &leaf);
                }
            }
            syn::Item::ExternCrate(e) => {
                let name = e.rename.as_ref().map_or(&e.ident, |(_, alias)| alias);
                // `extern crate self as me;` names the crate root of the crate it
                // is in, which a path spells `crate`. Binding it to `self` would
                // point at the module the line is written in.
                let target = if e.ident == "self" {
                    "crate".to_string()
                } else {
                    e.ident.to_string()
                };
                // No rule checks an `extern crate` line, so nothing has decided
                // on the crate yet.
                collected
                    .names
                    .entry(name.to_string())
                    .or_insert(Binding::Import {
                        target,
                        decided: Checked::default(),
                    });
            }
            syn::Item::Struct(i) => declare(&mut collected.names, &i.ident),
            syn::Item::Enum(i) => declare(&mut collected.names, &i.ident),
            syn::Item::Union(i) => declare(&mut collected.names, &i.ident),
            syn::Item::Trait(i) => declare(&mut collected.names, &i.ident),
            syn::Item::Type(i) => declare(&mut collected.names, &i.ident),
            syn::Item::Mod(i) => declare(&mut collected.names, &i.ident),
            _ => {}
        }
    }

    fn collect_leaf(&self, origin: &Origin, collected: &mut Collected, leaf: &ResolvedUse) {
        let Some(binding) = &leaf.binding else {
            // A glob binds no name: it only says where more names come from.
            if let Some(glob) = self.glob_source(origin, &leaf.path) {
                collected.globs.push(glob);
            }
            return;
        };
        let bound = match SuperTarget::of(&binding.target) {
            Some(sup) => self.bind_super(origin, &sup, leaf, binding),
            None => as_written(leaf, binding),
        };
        // The first import of a name stands; a local item wins over any of
        // them whatever the order.
        collected.names.entry(binding.name.clone()).or_insert(bound);
    }

    fn self_binding(&self, self_ty: &syn::Type) -> Binding {
        let syn::Type::Path(type_path) = self_ty else {
            return Binding::Local;
        };
        let path = &type_path.path;
        let Some(head) = path.segments.first() else {
            return Binding::Local;
        };
        if type_path.qself.is_some() {
            return Binding::Local;
        }
        let head = head.ident.to_string();
        let tail = join("", path.segments.iter().skip(1));
        let (target, head_lines) = if path.leading_colon.is_some() {
            (format!("{head}{tail}"), Checked::default())
        } else {
            match self.lookup(&head).map(|found| found.seen_from_here(&head)) {
                Some(Seen::Import { target, decided }) => {
                    (format!("{target}{tail}"), decided.continued(&tail))
                }
                Some(Seen::Local) => return Binding::Local,
                None => (format!("{head}{tail}"), Checked::default()),
            }
        };
        // The self type was checked as a path where the `impl` names it, and
        // the lines that gave its head the path went on to it.
        Binding::Import {
            decided: Checked::line(target.clone(), target.clone()).then(head_lines),
            target,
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
        self.push(Frame::Inner(InnerFrame { names }))
    }
}

/// A `use` leaf kept as written: its target is the path of the line, and the
/// line is the only one that checked it.
fn as_written(leaf: &ResolvedUse, binding: &UseBinding) -> Binding {
    Binding::Import {
        target: binding.target.clone(),
        decided: Checked::line(leaf.path.clone(), binding.target.clone()),
    }
}

fn declare(names: &mut HashMap<String, Binding>, ident: &syn::Ident) {
    names.insert(ident.to_string(), Binding::Local);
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

    /// A line `written`, that named the name `named`, `up` modules above.
    fn checked_line(written: &str, named: &str, up: usize) -> CheckedPath {
        CheckedPath {
            written: written.to_string(),
            named: named.to_string(),
            up,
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
            full: full.to_string(),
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
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Unbound);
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
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Unbound);
    }

    #[test]
    fn underscore_rename_binds_nothing() {
        let b = module("use uuid::Uuid as _;");
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Unbound);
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
        assert_eq!(b.resolve(&path("Uuid2::f")), Resolution::Unbound);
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
    fn unresolvable_heads_are_unbound() {
        let b = module("use uuid::Uuid;\nuse crate::Foo;\nuse super::Bar;");
        for p in [
            "Uuid",
            "::Uuid::new_v7",
            "crate::Uuid::new_v7",
            "self::Uuid::new_v7",
            "super::Uuid::new_v7",
            "other::Uuid::new_v7",
        ] {
            assert_eq!(b.resolve(&path(p)), Resolution::Unbound, "{p}");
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
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Unbound);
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
        assert_eq!(b.resolve(&path("Uuid::new_v7")), Resolution::Unbound);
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

        let mut glob = nested("use uuid::Uuid;", "");
        glob.enter_block(&stmts("use super::*;"));
        assert_eq!(glob.resolve(&path("Uuid::new_v7")), Resolution::Unbound);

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
}
