# Declarative Rules (No Code Required)

Define architecture constraints directly in `arch-lint.toml`. When a review catches a pattern you want to prevent, add a TOML block — no Rust code needed. [Back to README](../README.md).

## Scope-Based Dependency Control

```toml
# Define architectural scopes
[[scopes]]
name = "domain"
paths = ["src/domain/**"]

[[scopes]]
name = "infra"
paths = ["src/infra/**"]

[[scopes]]
name = "handler"
paths = ["src/handler/**"]

# Domain must not import infrastructure
[[deny-scope-dep]]
from = "domain"
to = ["infra"]
message = "Domain layer must not depend on infrastructure. Use ports/adapters."

# Domain must not use database crates directly
[[restrict-use]]
name = "no-db-in-domain"
scope = "domain"
deny = ["sqlx::*", "diesel::*", "sea_orm::*"]
message = "Database access belongs in the infra layer."
```

Both `[[restrict-use]]` and `[[deny-scope-dep]]` check `use` imports **and**
inline qualified paths (e.g. `sqlx::query(...)` or `crate::infra::Db::new()`
written without a `use`). To restrict a rule to `use` statements only, set
`check-inline = false` on that rule.

`[[restrict-use]]` also resolves the names a `use` brings into scope, so a deny
that points deeper than `use` can import still catches the short form. With
`deny = ["uuid::Uuid::new_v7"]`, `use uuid::Uuid;` followed by
`Uuid::new_v7()` is reported (as `` `Uuid::new_v7` (resolves to
`uuid::Uuid::new_v7`) ``), and so are `use uuid::Uuid as U;` with `U::new_v7()`
and `use chrono::{self, Utc};` with `Utc::now()` against `chrono::Utc::now`.
Names are looked up the way Rust does it: a `mod` does not see the imports of
the enclosing module (unless it takes them with `use super::`, see below), a
block sees them and its own `struct` / `enum` /
`trait` / `type` / `mod` (or a type parameter) hides one of the same name,
and `Self` in an `impl` stands for the self type.

A path is matched as written first, then through the import. The path through
the import is tried only when the import itself (`uuid::Uuid`) is matched by
neither `deny` nor `except` of that rule: the `use` line has already decided
it. For a name a nested `mod` takes from its parent, any `use` line on the way
decides it: the parent's import, the nested `use super::X;` or the
`use super::*;` line. So with `deny = ["sqlx::**"]`, `use sqlx::Pool;` is the one report and
`Pool::connect()` after it adds none, and an allow on the `use` line still
covers the places the name is used. A path is reported once.

What follows from that, and what is not followed:

- `except` is asymmetric. With `deny = ["uuid::**"]` and
  `except = ["uuid::Uuid"]`, `use uuid::Uuid;` makes `Uuid::new_v7()`
  acceptable, while `uuid::Uuid::new_v7()` written in full is reported. To
  forbid a function of a type, deny it by name rather than excepting the type.
- A name that resolves to an item of the same file (`mod uuid { .. }`) is
  matched as written only, so it can hit a deny for an external crate of the
  same name, as before.
- A nested `mod` sees the names its parent binds when it takes them with
  `use super::X;` or `use super::*;` (and `super::super::` for two levels),
  as long as the parent is in the same file. A `use super::X;` at the top of a
  file, whose parent is another file, stays as written (`super::X`), and so do
  chains of `use crate::X` / `use self::X`. An item the parent declares itself
  (`struct Item;`, `mod infra;`) is reached as the path to it from the nested
  module (`super::Item`), the same as writing that path out.
- Glob imports other than `use super::*;` at the top of a module
  (`use uuid::*;`, or `use super::*;` inside a function body), `pub use`
  re-exports, type aliases, qualified self types (`<Uuid>::new_v7()`), method
  call syntax and the inside of macros are not resolved. A glob in an inner
  block can hide a named import of the outer scope without being noticed;
  suppress such a report with an allow. This holds for the import of a crate
  name too: with `use app_infra;` at the top of a module and a glob of the
  crate's own modules in a function body, `app_infra::db::connect()` in that
  body is still followed as the dependency, as the import of an outer scope is
  (see [How scope paths resolve](#how-scope-paths-resolve)).

`[[deny-scope-dep]]` and `[[layering]]` follow the names a `use` binds for
inline paths as well; see [Names bound by `use`](#names-bound-by-use).

`[[restrict-use]]` accepts an `except` list — a path that matches it is never
reported, even when it matches `deny`. `[[scopes]]` accepts an `exclude` list —
a file matching it is not part of the scope even when it matches `paths`, and
that applies to every rule kind that uses the scope:

```toml
[[scopes]]
name = "domain"
paths = ["src/domain/**"]
exclude = ["src/**/tests/**"]   # test helpers are not domain code

[[restrict-use]]
name = "no-db-in-domain"
scope = "domain"
deny = ["sqlx::**"]
except = ["sqlx::types::*"]     # the type wrappers are fine
message = "Database access belongs in the infra layer."
```

## Ordered Layers

```toml
[[layering]]
name = "clean-arch"                    # optional, defaults to "layering"
order = ["handler", "domain", "infra"] # scope names, top to bottom
adjacent_only = false                  # optional, default false
message = "Layers may only depend downward."
severity = "error"                     # optional, default error
check-inline = true                    # optional, default true
```

Each entry of `order` must be a declared `[[scopes]]` name; at least two,
no duplicates. A layer may depend on any layer **below** it — referencing a
layer above it is a violation (ALD004), and with `adjacent_only = true` so is
skipping past the next layer down. One `[[layering]]` replaces the
`[[deny-scope-dep]]` matrix you would otherwise write by hand.

> Use `[[layering]]`, not `[[layers]]`: the latter key selects the
> tree-sitter engine.

## Attributes on Items

```toml
[[deny-attr]]
name = "no-orm-derives-in-domain"
scope = "domain"                       # or files = [...]
attrs = ["derive(sqlx::FromRow)", "serde::Serialize"]
on = ["struct", "enum"]                # optional, default: every kind
message = "Domain types must stay ORM-agnostic."
severity = "error"

[[require-attr]]
name = "instrument-handlers"
scope = "handler"
attrs = ["tracing::instrument"]        # the item must carry at least one
on = ["fn"]
visibility = "pub"                     # optional: "pub" (default) | "any"
message = "Handlers must be instrumented."
severity = "warning"                   # optional, default warning (deny-attr defaults to error)
```

`on` accepts `struct`, `enum`, `fn`, `trait`, `impl`, `mod`, `type`, `const`,
`static`, `union`. Only module-level and impl-level items are inspected —
items declared inside a function body are ignored.

**How an attribute pattern matches.** The attribute's own path is rendered with
`::` (`#[tracing::instrument]` → `tracing::instrument`, `#[derive(..)]` →
`derive`) and compared to the pattern. A pattern written as `derive(P)` matches
only derive lists; a bare pattern matches the attribute path *or* an entry of a
derive list. A derive entry matches when it equals the pattern in full or when
its **last segment** equals the pattern — so `FromRow` matches both
`#[derive(FromRow)]` and `#[derive(sqlx::FromRow)]`, while `sqlx::FromRow`
matches only `#[derive(sqlx::FromRow)]`.

**Visibility.** `visibility = "pub"` selects items declared `pub`. Items of a
trait definition inherit the trait's visibility, and items of a `impl Trait for
T` block (and `impl` blocks themselves) count as public.

## Naming

```toml
[[naming]]
name = "domain-ports"
scope = "domain"
item = "trait"                          # struct|enum|trait|fn|mod|type|const|static
pattern = "^[A-Z][A-Za-z0-9]*(Repository|Port)$"
visibility = "pub"                      # optional: "pub" (default) | "any"
message = "Domain traits are ports: name them *Repository or *Port."
severity = "warning"                    # optional, default warning
```

Every item of that kind whose identifier does not match the regex is reported
(ALD007). An invalid regex is a config error, not a silent skip.

## Return Types

```toml
[[require-return]]
name = "handlers-return-app-result"
scope = "handler"
visibility = "pub"                      # optional, default "pub"
async = true                            # optional: only async (or only sync) fns
pattern = "^Result<.*,\\s*AppError>$"
message = "Handlers must return Result<_, AppError>."
severity = "error"

[[deny-return]]
name = "no-string-errors"
scope = "handler"
visibility = "pub"                      # optional, default "pub"
async = true                            # optional: only async (or only sync) fns
pattern = "^Result<.*,\\s*String>$"
message = "Return AppError, not String."
severity = "error"                      # optional, default error
```

The two are a pair, like `[[require-attr]]` and `[[deny-attr]]`: they take the
same keys and look at the same functions, and `[[require-return]]` (ALD008)
reports a function whose return type does **not** match `pattern`, while
`[[deny-return]]` (ALD012) reports one whose return type **does** match it. A
deny report reads like this:

```text
ALD012 no-string-errors at src/handler/users.rs:12:14
  error: Return AppError, not String.: `fn find` returns `Result<User, String>`, denied by `^Result<.*,\s*String>$`
```

The return type is rendered from the AST and normalized before matching: no
spaces around `<`, `>` and `::`, none after `&`, exactly one space after `,`,
and no `,` before a closing `>`. So `Result < Vec < u8 > , AppError >` is
matched as `Result<Vec<u8>, AppError>`, `& 'static str` as `&'static str`, and
a type that `rustfmt` folded over several lines, with a `,` after its last
argument, as the same one-line type. A function with no return type is matched
as `()`. Free functions and impl/trait methods are checked; nested functions
are not.

A type alias is not resolved: a function that returns `AppResult<User>` is
matched as `AppResult<User>`, whatever `AppResult` stands for. Write the
pattern for the name the code uses.

## Field and Parameter Types

```toml
[[deny-type]]
name = "typed-domain-values"
scope = "domain"
on = ["field", "param"]                 # optional: "field" | "param", default both
names = "^(id|kind|mode|status|state)$|_(id|kind|mode|status|state)$"
types = "^(Option<)?&?(String|str)>?$"
message = "parse it once at the boundary: an enum for a closed set, a newtype for an id."
severity = "error"                      # optional, default error
```

`[[deny-type]]` (ALD013) reports a named field or parameter whose **name**
matches `names` **and** whose **type** matches `types`: a bare `String` for a
value that has a domain type (an `id`, a `status`, a `kind`). Both are regexes
and, like the others, may match anywhere in the text; anchor them with `^` and
`$` for a whole-name or whole-type match. An invalid regex is a config error,
reported with the key that holds it (`deny-type 'typed-domain-values'.names`).

With this `src/domain/job.rs`:

```rust
pub struct Job {
    pub id: String,
    pub note: String,
}

pub fn find(job_id: &str) {}
```

```text
ALD013 typed-domain-values at src/domain/job.rs:2:9
  error: parse it once at the boundary: an enum for a closed set, a newtype for an id.: field `id` of `struct Job` is `String`
ALD013 typed-domain-values at src/domain/job.rs:6:13
  error: parse it once at the boundary: an enum for a closed set, a newtype for an id.: parameter `job_id` of `fn find` is `&str`
```

`on` picks where to look. `field` is a named field of a `struct`, a `union` or
an `enum` variant; `param` is a named parameter of a function, an `impl` method
or a `trait` method. Omit `on` to look at both; an empty `on` is a config error.
The name is compared as written, without the `r#` of a raw
identifier, and the field of an enum variant is reported with its variant
(`` field `Created.id` of `enum Event` ``): `names` is matched against the field
name alone.

The type is rendered the way a return type is (see [Return Types](#return-types)),
so `Option < String >` is `Option<String>` and `&str` has no space. The type is
compared **as written**: the lifetime and the path stay, so `&'static str` and
`std::string::String` do not match the `types` above, and a type alias is not
resolved. With `type Id = String;`, a field `id: Id` is `Id`, and `Id` is what
`types` sees. Write the regex for the spelling the code uses.

What has no name to match is not looked at: the field of a tuple struct (so the
newtype `struct JobId(String);` is the way out of this rule, not a hit), `self`,
and a parameter that destructures a pattern (`(a, b): (u8, u8)`) or is `_`.
The parameters of a closure and of a function in an `extern` block, and
anything declared inside a function body, are not looked at either.

**Suppressing it.** Rust does not accept an attribute on a field or on a
parameter in this position, so `#[arch_lint::allow(..)]` goes on the item that
declares it (the `struct`, the `enum`, the `fn`) or on an enclosing `mod`,
`impl` or `trait`. A comment is read at the name: put
`// arch-lint: allow(deny-type) reason="..."` at the end of the line that
declares the field or the parameter, or on the line directly above it. A
comment above the whole `struct` does not cover its fields. See
[Suppression](suppression.md#declarative-rules).

## Macro and Method Calls

```toml
[[deny-call]]
name = "domain-is-silent"
scope = "domain"                        # or files = [...]
macros = ["println", "eprintln", "dbg"] # optional, default none
methods = ["block_on"]                  # optional, default none
message = "The domain does not print or block."
severity = "error"                      # optional, default error
```

`[[deny-call]]` (ALD014) reports a call of a macro or a method whose name is on
its list: "the domain does not print", "handlers do not block". It covers what
`[[restrict-use]]` cannot, because a macro call and a method call are not paths
that rule looks at. At least one of `macros` and `methods` is required; a block
with neither is a config error.

With this `src/domain/service.rs`:

```rust
pub fn run(handle: Handle) {
    println!("running");
    let seen = dbg!(1);
    handle.block_on(fut);
}
```

```text
ALD014 domain-is-silent at src/domain/service.rs:2:5
  error: The domain does not print or block.: `println!`
ALD014 domain-is-silent at src/domain/service.rs:3:16
  error: The domain does not print or block.: `dbg!`
ALD014 domain-is-silent at src/domain/service.rs:4:12
  error: The domain does not print or block.: `.block_on()`
```

`macros` is matched against the last segment of the macro's path, written
without the `!`: `"println"` matches both `println!` and `std::println!`. A
macro is found wherever it is written (as a statement, in an expression, or in
an item, a type or a pattern) and is reported at that last segment. `methods`
is matched against the method name alone and reported at the method name, as in
`handle.block_on(fut)`. A name is one identifier, compared without the `r#` of a
raw identifier. `"println!"`, `"std::println"` and `".block_on"` could never
match, so each is a config error that names the entry
(`deny-call 'domain-is-silent'.macros[0]`).

**What it does not know.** The source does not say which type a receiver has,
so a method of that name on any type is reported, your own types included.
Put only distinctive names in `methods`: a name such as `get` or `map` would
report most of the code. The inside of a macro is not read, so in
`println!("{}", handle.block_on(fut))` only the `println!` is seen. A macro
imported under another name (`use std::println as p;`, then `p!()`) is `p`, and
`p` is not on the list. A function called by its path, such as
`futures::executor::block_on(fut)` or `Handle::block_on(&handle, fut)`, is a
path and not a method call: that is `[[restrict-use]]`'s.

**Suppressing it.** `[[deny-call]]` is suppressed the way `[[restrict-use]]` is.
`#[arch_lint::allow(..)]` on an enclosing `mod`, a free `fn`, an `impl` or a
`trait` covers the calls inside it. A comment is read at the call: put
`// arch-lint: allow(deny-call) reason="..."` at the end of the line of the
call, or alone on the line directly above it. An attribute on a method inside
an `impl` or a `trait` covers nothing, so put it on the `impl` or `trait`.
Code under `#[cfg(test)]` is checked too. See
[Suppression](suppression.md#declarative-rules).

## Crate Preference Enforcement

```toml
# Team decided: use tracing, not log
[[require-use]]
name = "prefer-tracing"
files = ["src/**"]
prefer = "tracing"
over = ["log"]
message = "Use tracing instead of log for structured logging."
```

## Cycles between scopes

```toml
[[acyclic]]
scopes = ["domain", "app", "infra"]   # omitted = every declared scope
severity = "error"                    # optional, default error
```

Project-wide, not per-file: after every file has been analyzed, `[[acyclic]]`
(ALD009) looks at the dependency graph between `[[scopes]]` and reports one
violation per cycle, however many scopes it passes through — the message
names every scope in the cycle plus the concrete path in order, and the text
report shows the other edge(s) of the cycle as `= note:` lines (the JSON
report carries the same information as `Violation.labels`), e.g.:

```text
ALD009 acyclic at src/domain/service.rs:1:23
  error: Cycle between scopes domain, infra: domain → infra → domain
  = note: infra → domain at src/infra/db.rs:1:29
```

`scopes` restricts the check to a subset of the declared scopes (a cycle that
only passes through an excluded scope is not reported); omit it to check
every declared scope. Overlapping `[[acyclic]]` blocks each report the same
cycle once — one violation per block that includes it, not a single merged
one.

An `// arch-lint: allow(acyclic) reason="..."` comment on the line, or an
`#[arch_lint::allow(acyclic, reason = "...")]` attribute on the `use` item
itself or on an enclosing `mod`/`fn`/`impl`/`trait`, removes that one site
from the graph before cycles are computed — same as `[[deny-scope-dep]]`
honors `allow` directives. Whether a `reason` is required depends on where
the directive is: an attribute never needs one, on an item or an enclosing
scope, same as everywhere else in arch-lint; a comment does, on an
error-severity rule. A comment directive without a reason that suppresses a
site on an edge lying on a cycle (computed before suppression) reports the
usual missing-reason warning at that site instead of silently dropping the
violation, even if another, reasoned `allow` anywhere else on the cycle also
breaks it.

## Independent scopes

```toml
[[independent]]
scopes = ["billing", "shipping", "catalog"]
severity = "error"   # optional, default error
```

Project-wide, like `[[acyclic]]`: after every file has been analyzed,
`[[independent]]` (ALD010) looks at the dependency graph between
`[[scopes]]` and reports one violation per offending edge — any reference
from one of `scopes` to another, in either direction — rather than only a
cycle. This is the "these N scopes must not depend on each other at all"
rule teams otherwise write as `N × (N - 1)` `[[deny-scope-dep]]` entries
that drift as soon as a scope is added; `[[independent]]` needs no other
config change when a scope joins the set. `scopes` is required and needs at
least two entries — unlike `[[acyclic]]`, there is no "every declared scope"
default, since independence is only meaningful for a named set.

```text
ALD010 independent at src/billing/service.rs:1:29
  error: Independent scopes billing and shipping must not depend on each other: billing → shipping
```

Each direction is reported separately: `billing → shipping` and
`shipping → billing` are two violations, one per edge, each at the first
non-suppressed site of that edge, with the edge's other sites attached as
`= note:` lines (same as `[[acyclic]]`'s other-edge labels, but here they
are other occurrences of the *same* edge).

An `// arch-lint: allow(independent) reason="..."` comment on the line, or
an `#[arch_lint::allow(independent, reason = "...")]` attribute on the `use`
item itself or on an enclosing `mod`/`fn`/`impl`/`trait`, removes that one
site before edges are computed — same mechanism, same reason requirement,
as `[[acyclic]]` (unlike `[[acyclic]]`, the missing-reason warning does not
depend on the site lying on a cycle: every in-scope edge is an offence).

## Allow-list dependencies

```toml
[[allow-dep]]
from = "domain"
to = ["shared"]          # the complete list of declared scopes `domain` may depend on
severity = "error"       # optional, default error
```

Project-wide, like `[[acyclic]]` and `[[independent]]`: after every file has
been analyzed, `[[allow-dep]]` (ALD011) looks at the dependency graph
between `[[scopes]]` and reports one violation per edge `from → X`
where `X` is a declared scope not in `to` — the inverse of
`[[deny-scope-dep]]`'s deny-list, for teams that would rather enumerate what
`from` *may* depend on than what it must not. A dependency on a path that
resolves to no declared scope (an external crate, an unscoped file) is
never a violation, the same as `[[deny-scope-dep]]`. `to = []` forbids
every declared-scope dependency from `from`. Several `[[allow-dep]]` blocks
may share the same `from`; each is checked independently against its own
`to`, so one block's allow-list never widens another's. Give each a `name`
when they do — otherwise they share the display name `allow-dep:<from>`,
and an `allow(allow-dep:<from>)` comment suppresses all of them at once.

```text
ALD011 allow-dep:domain at src/domain/b.rs:1:23
  error: Scope `domain` may only depend on [shared]: domain → infra
```

Each offending edge is reported at its first non-suppressed site, with the
edge's other non-suppressed sites attached as `= note:` lines, the same as
`[[independent]]`. An `// arch-lint: allow(allow-dep) reason="..."` comment
on the line, or an `#[arch_lint::allow(allow-dep, reason = "...")]`
attribute on the `use` item itself or on an enclosing
`mod`/`fn`/`impl`/`trait`, removes that one site before edges are computed
— same mechanism, same reason requirement, as `[[independent]]`: every
in-scope edge is an offence, so the missing-reason warning does not depend
on the site lying on a cycle.

## How scope paths resolve

The rules that follow references between scopes — `[[deny-scope-dep]]`,
`[[layering]]` and the graph rules `[[acyclic]]`, `[[independent]]` and
`[[allow-dep]]` — map a `crate::a::b`, `self::a` or `super::a` path to the
file it names (`src/a/b.rs` or `src/a/b/mod.rs`) and look up the scope that
file belongs to.

- **Scope globs** (`paths`, `exclude`) are relative to the analyzer root,
  whatever the layout.
- **`crate::`, `self::` and `super::`** resolve against the library of the
  package the *referencing* file belongs to: the nearest ancestor directory,
  within the analyzer root, whose `Cargo.toml` has a `[package]` table. A
  virtual manifest (`[workspace]` only) is not a package. A file under no
  package resolves against the analyzer root. The library's modules are looked
  up in the directory of its crate root file: `src/` (`src/lib.rs`), or, with
  `[lib] path = "lib/lib.rs"`, `lib/`. A file's `self::` and `super::` start
  from its module in that library (`lib/domain/mod.rs` is `crate::domain`). A
  file in the package directory that is named like that directory (`src.rs`) is
  not under it, so it is no module of the library.
- **Another package under the analyzer root** is reached by the name the
  referencing package's `Cargo.toml` gives it: its library crate name
  (`[lib] name`, or the package name with `-` turned into `_`), or the key of a
  renamed dependency (`db = { package = "app-infra", path = "../app-infra" }`
  makes `db::` mean `app-infra`). `{ workspace = true }` is taken from the
  nearest `[workspace]` manifest above the package (or `package.workspace`). A
  file in `src/` sees `[dependencies]`; one in `tests/`, `examples/` or
  `benches/` also sees `[dev-dependencies]`; the build script (`build.rs`, or
  `package.build`; none with `build = false`) sees `[build-dependencies]`; each
  with its `[target.*]` form. `app_infra::db::connect` then resolves like
  `crate::db::connect` inside `app-infra`. Only packages of edition 2018 or
  later are followed (a package without an `edition` is of edition 2015).
- The first segment is taken as a crate only when nothing in the file can be
  that name. An item the file declares (`mod app_infra;`) or an import is that
  name; a parent's item taken with `use super::*;` is the path to it
  (`super::app_infra`). A glob of the crate's own modules
  (`use crate::prelude::*;`, `use helpers::*;`, `use Kind::*;` of an imported
  `Kind`) could bring any name, so in its module (and in modules that take it
  with `use super::*;`) a path in code that starts with a name the file does
  not declare is not followed. A `use` line is still followed: rustc stops a
  `use` line whose first segment both a glob and a dependency name (E0659), so
  in a file that compiles it is the dependency. A name bound by such a line
  (`use app_infra as infra;`) is the dependency in code too, so `infra::x()`
  is followed. A glob of an external crate (`use std::io::prelude::*;`) or of
  an enum declared in the same module does not stop a path in code either. An
  item macro
  hides the names that appear in its tokens other than as the start of a path
  (`cfg_if! { .. mod sys; }` hides `sys`; `lazy_static! { static ref POOL:
  app_infra::Pool = .. }` does not hide `app_infra`); an item macro with a glob
  import inside (`cfg_if! { .. pub use self::imp::*; }`) counts as a glob of the
  crate's own modules; `include!` and other `include`-named macros hide every
  name. Run with `RUST_LOG=arch_lint_core=debug` to see each reference skipped
  this way. A leading `::` always means a crate.

So one config at a workspace root covers its member crates, with scopes
written as paths from that root:

```toml
# arch-lint.toml at the workspace root; members live under crates/
[[scopes]]
name = "domain"
paths = ["crates/app-core/src/domain/**"]

[[scopes]]
name = "infra"
paths = ["crates/app-core/src/infra/**"]

[[deny-scope-dep]]
from = "domain"
to = ["infra"]
message = "Domain must not depend on infra."
```

`crate::infra::db::connect()` in `crates/app-core/src/domain/mod.rs` resolves
to `crates/app-core/src/infra/db.rs` (or `.../db/mod.rs`) and is reported.

The same config layers the member crates of a workspace when scopes are the
crates:

```toml
[[scopes]]
name = "domain"
paths = ["crates/app-domain/src/**"]

[[scopes]]
name = "infra"
paths = ["crates/app-infra/src/**"]

[[deny-scope-dep]]
from = "domain"
to = ["infra"]
message = "Domain must not use infra."
```

With `app-infra = { path = "../app-infra" }` in the `[dependencies]` of
`app-domain`, `use app_infra::db::Pool;` and `app_infra::db::connect()` in
`crates/app-domain/src/` resolve to `crates/app-infra/src/db/...` and are
reported, and so are they as edges of `arch-lint graph`.

Limitations:

- `[lib] path` is read; the `path` of `[[bin]]`, `[[test]]`, `[[example]]` and
  `[[bench]]` is not. A binary under `src/` (`src/main.rs`, `src/bin/*.rs`)
  resolves `crate::` against the library's source directory, whatever its own
  modules are; when the library's directory is not `src/`, the files under
  `src/` (`src/main.rs` included) are taken as files of a binary and their
  `self::` / `super::` paths are not followed. When the library's root file is
  in the package directory itself (`[lib] path = "lib.rs"`), files under `src/`
  other than `src/main.rs` and `src/bin/` are modules of the library
  (`crate::src::..`). Code under `#[cfg(test)]` in `src/` does not see
  `[dev-dependencies]`.
- A build script placed under the library's directory (`build = "src/build.rs"`)
  is not a module of the library.
- A `[lib] path` that leaves the package directory is not followed: the package
  is then taken to have no library, and `crate::` paths in it reach no scope
  (logged at debug level).
- Files under `tests/`, `examples/` and `benches/` are tests, examples and
  benches even when `[lib] path` puts the library's root in one of those
  directories.
- Modules placed with a `#[path = "..."]` attribute are looked up where the
  convention puts them, not where the attribute says.
- `crate::` in a file under `tests/`, `examples/`, `benches/` or
  `src/bin/*.rs` — each its own crate — still maps to the library's source
  directory; `self::` and `super::` are not resolved there.
- References to other packages are followed only for packages under the
  analyzer root, by the names the referencing package's own `Cargo.toml`
  declares for the target the file belongs to. A version-only or git
  dependency, a crate outside the analyzer root, a dependency replaced through
  `[patch]`, and the package's own library named from its tests, binaries or
  examples (`my_crate::...`) are not followed. Neither are packages of edition
  2015, including those with no `edition`. Bare paths of the package's own
  modules and `pub use` re-export chains are not followed.
- In a module that has a glob of the crate's own modules (`use crate::prelude::*;`,
  `use helpers::*;`, `use super::*;` reaching another file, or `use Kind::*;` of
  an imported `Kind`), a path in code that starts with a name of another
  package (`app_infra::db::connect()`) is not followed, and neither in modules
  that take that module's names with `use super::*;`. Such a glob could bring
  in a name equal to a dependency's. `use` lines are followed (see above), and
  so are the paths through a name a `use` line binds. Globs of external crates
  (`use std::io::prelude::*;`) and of an enum declared in the same module do
  not have this effect. With `RUST_LOG=arch_lint_core=debug` each skipped
  reference is logged.
- An item macro hides the names that appear in its tokens other than as the
  start of a path, an item macro with a glob import inside counts as a glob of
  the crate's own modules even when the glob is of an external crate, and
  `include!` or any macro whose name starts with `include` hides every name in
  its module (see above). Unlike a glob, an item macro hides the names of `use`
  lines too.
- A crate root's `extern crate x as name;` is not seen from other files. When a
  dependency in `Cargo.toml` has the same `name`, a path starting with `name`
  is taken to that dependency and can be reported wrongly (rustc takes `name`
  to the crate `x`).
- A name the file declares is never taken as a crate, whatever its
  `#[cfg(..)]`.
- A path that is only a crate name (`use app_infra as infra;`) reaches no scope
  by itself; the paths through the name it binds are reported where they are
  written.
- `{ workspace = true }` is taken from the nearest manifest with `[workspace]`
  above the package (or `package.workspace`) among the manifests the analysis
  sees; membership is not checked. When the analyzer root is narrowed to one
  member, inherited entries are not followed (logged at debug level).
- Some names cannot be seen, and a path that starts with one equal to a
  dependency's name is taken to the dependency and can be reported wrongly;
  allow it where it is written. These are:
  - names a macro builds from pieces (`paste!`), writes from its own
    definition, or makes from a name it is given only before `::`
    (`m!(app_infra::x)` expanding to `mod app_infra {}`)
  - names a procedural macro (attribute, derive or function-like) generates
  - names a statement macro inside a function defines
  - a name an external crate's glob import brings in
  - a name that a glob in an inner block (a function body) brings in, when the
    module has a `use app_infra;` or another import of the name: the import is
    followed, as an import of an outer scope always is, whatever such a glob
    could shadow it with
- When the analyzer root is inside a package (say `crates/app-core/src`), no
  manifest is seen and paths resolve against the analyzer root.
- A package whose `Cargo.toml` is excluded from the analysis (but whose
  sources are not) is not seen: its files are attributed to the enclosing
  package. A manifest that cannot be parsed is skipped the same way, with a
  warning.

### Names bound by `use`

An inline path is resolved as written first. When that reaches no scope, and
its first segment is a name a `use` of the file binds, the path through the
name is tried: with `use crate::infra;` in scope, `infra::db::connect()` is the
path `crate::infra::db::connect`. This is what the same lookup does for
`[[restrict-use]]` (see above); a rename (`use crate::infra as i;`), `self` in a
group (`use crate::infra::{self};`) and `Self` in an `impl` are followed too.
A scope narrower than the module that is imported (`paths = ["src/infra/db/**"]`
and `use crate::infra;`) is the case that needs it: the `use` line names a file
outside the scope, and only the path through the name reaches it. A report for
such a path shows both, `` `infra::db::connect` (resolves to
`crate::infra::db::connect`) ``, and the graph site keeps the path as written.

The path through the name is considered only when the `use` line has not
already decided that dependency (for a name a nested `mod` takes from its
parent, any `use` line on the way: the parent's import, the nested
`use super::X;` or the `use super::*;` line), so the same dependency is not
reported twice and an allow on the `use` line is not undone where the name is
used:

- `[[deny-scope-dep]]` and `[[layering]]` decide it per rule. If the `use` line
  reaches a scope that the rule denies, the `use` line is the report (or the
  suppression) and the places the name is used add none. A rule that does not
  deny the scope the `use` line reaches has not decided anything, so it reports
  the path through the name if that reaches a scope it denies.
- The graph (`[[acyclic]]`, `[[independent]]`, `[[allow-dep]]`,
  `arch-lint graph`) records no site for a name whose `use` line already
  recorded one, whichever scope the path through the name reaches, because a
  graph site belongs to no rule and so cannot carry the allow of the `use` line
  to the places the name is used. With `infra = ["src/infra/mod.rs"]` and
  `infra-db = ["src/infra/db/**"]`, a `domain` file with `use crate::infra;`
  and `infra::db::connect()` gives the edge `domain → infra` and none to
  `infra-db`; the per-file rules still report the reference to `infra-db`. A
  `use` line that reaches no scope, or only the scope the file itself belongs
  to, records nothing, so the path through the name is recorded.

What is not followed:

- Everything `[[restrict-use]]` does not resolve (see above): globs other than
  `use super::*;` at the top of a module, `pub use` re-exports, type aliases,
  qualified self types, method call syntax and the inside of macros.
- Only the type namespace is tracked, and of two imports of one name the first
  stands. With `use crate::app::db;` (a function) before
  `use crate::infra::db;` (a module), `db::pool::connect()` resolves to
  `crate::app::db::pool::connect` and a reference into an infra scope is
  missed. Whether a `use` leaf is a function or a module cannot be told from
  the syntax.
- `use crate::infra::{self};` as a `use` line is still the path
  `crate::infra::self`, so a scope that names the module file exactly
  (`paths = ["src/infra/mod.rs"]`) is not reached by that line. The inline
  paths through the name it binds are.
- A name bound to another package of the project (`use app_infra as infra;`)
  is followed: `infra::db::connect()` is reported where it is written, as the
  path `app_infra::db::connect` (`` `infra::db::connect` (resolves to
  `app_infra::db::connect`) ``). The `use` line itself, which is only the
  package, reaches no scope. See [How scope paths resolve](#how-scope-paths-resolve)
  for what is a package.
- A path that starts with a module the file itself declares (`mod db;`
  followed by `db::connect()`) is a name of the file, not an import, and is
  not followed. Write `self::db::connect()` to have it checked.
- `extern crate self as me;` in a crate root makes `me` visible in every
  module of the crate; only the module that declares it is followed.

## Real-World Example: Review Feedback to Rule

**Before** — a reviewer has to say this every time:

> "Don't call sqlx directly from the domain layer. Use the repository trait."

**After** — add to `arch-lint.toml`:

```toml
[[scopes]]
name = "domain"
paths = ["src/domain/**"]

[[restrict-use]]
name = "no-sqlx-in-domain"
scope = "domain"
deny = ["sqlx::*"]
message = "Use repository traits instead of direct DB access in domain."
```

Now `cargo test` catches it automatically. The reviewer never has to say it again. The AI never generates it unchecked again.

