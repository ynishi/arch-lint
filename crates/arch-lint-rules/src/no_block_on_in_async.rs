//! Rule to forbid `block_on` inside async code.
//!
//! # Rationale
//!
//! Calling `block_on` from code that runs on an async task blocks the
//! executor's thread, and with Tokio it panics ("Cannot start a runtime from
//! within a runtime"). `no-sync-io` (AL002) covers blocking I/O; this rule
//! covers waiting for a future from inside one.
//!
//! # Detected Patterns
//!
//! ```ignore
//! // BAD: a path call and a method call named `block_on`
//! pub async fn refresh() {
//!     futures::executor::block_on(load());
//!     tokio::runtime::Handle::current().block_on(load());
//! }
//!
//! // BAD: an `async` block runs on an async task, wherever it is written
//! fn start() -> impl Future<Output = ()> {
//!     async { futures::executor::block_on(load()) }
//! }
//! ```
//!
//! The rule goes by the name, so a method of your own called `block_on` is
//! reported too.
//!
//! # Not Detected
//!
//! Code that does not run on the async task, or cannot be shown to:
//!
//! - A closure that is not `async`. This is what `spawn_blocking(move || ..)`
//!   and `thread::spawn(|| ..)` take. A closure that is called on the spot
//!   inside an async function is missed with them.
//! - A nested `fn` that is not `async`, including one inside an `async fn`.
//! - Anything inside a macro invocation, such as `tokio::select!` and `join!`.
//!
//! # Good Patterns
//!
//! ```ignore
//! // GOOD: wait with `.await`
//! pub async fn refresh() {
//!     load().await;
//! }
//!
//! // GOOD: block on a thread meant for it
//! pub async fn refresh(handle: Handle) {
//!     tokio::task::spawn_blocking(move || handle.block_on(load())).await;
//! }
//! ```
//!
//! # Configuration
//!
//! - `allow_in_tests`: Allow in test code (default: true; false under `strict`)
//!
//! # Suppression
//!
//! - `#[arch_lint::allow(no_block_on_in_async)]` on the function, `impl` block
//!   or module. On a method of an `impl` block or a default method of a trait,
//!   it goes on the method. An allow on the `trait` itself is not read.
//! - `// arch-lint: allow(no-block-on-in-async)` comment

use crate::allow_comment::{self, AllowTarget};
use arch_lint_core::utils::ScopeTracker;
use arch_lint_core::{FileContext, Location, Rule, Severity, Suggestion, Violation};
use syn::visit::Visit;
use syn::{
    Expr, ExprAsync, ExprCall, ExprClosure, ExprMethodCall, ImplItemFn, Item, ItemFn, ItemImpl,
    ItemMod, Signature, TraitItemFn,
};

/// Rule code for no-block-on-in-async.
pub const CODE: &str = "AL015";

/// Rule name for no-block-on-in-async.
pub const NAME: &str = "no-block-on-in-async";

/// The method or function name the rule looks for.
const BLOCK_ON: &str = "block_on";

/// Forbids `block_on` inside async code.
#[derive(Debug, Clone)]
pub struct NoBlockOnInAsync {
    /// Allow in test code.
    pub allow_in_tests: bool,
    /// Custom severity.
    pub severity: Severity,
}

impl Default for NoBlockOnInAsync {
    fn default() -> Self {
        Self::new()
    }
}

impl NoBlockOnInAsync {
    /// Creates a new rule with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            allow_in_tests: true,
            severity: Severity::Warning,
        }
    }

    /// Sets whether to allow in test code.
    #[must_use]
    pub fn allow_in_tests(mut self, allow: bool) -> Self {
        self.allow_in_tests = allow;
        self
    }

    /// Sets the severity level.
    #[must_use]
    pub fn severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }
}

impl Rule for NoBlockOnInAsync {
    fn name(&self) -> &'static str {
        NAME
    }

    fn code(&self) -> &'static str {
        CODE
    }

    fn description(&self) -> &'static str {
        "Forbids block_on inside async code"
    }

    fn default_severity(&self) -> Severity {
        self.severity
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        // Skip test files if configured
        if self.allow_in_tests && ctx.is_test {
            return Vec::new();
        }

        let mut visitor = BlockOnVisitor {
            ctx,
            rule: self,
            violations: Vec::new(),
            scope: ScopeTracker::new(NAME).with_allow_in_tests(self.allow_in_tests),
            execution: Execution::Sync,
        };

        visitor.visit_file(ast);
        visitor.violations
    }
}

/// Whether the code being visited runs on an async task.
#[derive(Clone, Copy)]
enum Execution {
    /// Plain code: a `fn` that is not `async`, a closure that is not `async`,
    /// or an item.
    Sync,
    /// An `async fn`, an `async` block or an `async` closure.
    Async,
}

impl Execution {
    /// The execution of a function body, from its signature.
    fn of(sig: &Signature) -> Self {
        if sig.asyncness.is_some() {
            Self::Async
        } else {
            Self::Sync
        }
    }
}

struct BlockOnVisitor<'a> {
    ctx: &'a FileContext<'a>,
    rule: &'a NoBlockOnInAsync,
    violations: Vec<Violation>,
    scope: ScopeTracker,
    /// Changed only where the code being visited starts or stops running on an
    /// async task: `fn`s, `async` blocks, closures and items.
    execution: Execution,
}

impl BlockOnVisitor<'_> {
    /// Runs `walk` with `execution` as the execution of the code it visits,
    /// and restores the enclosing one afterwards.
    fn run_as(&mut self, execution: Execution, walk: impl FnOnce(&mut Self)) {
        let saved = std::mem::replace(&mut self.execution, execution);
        walk(self);
        self.execution = saved;
    }

    /// Reports a `block_on` named by `ident`, when the code runs on an async
    /// task and nothing suppresses it.
    fn report(&mut self, ident: &proc_macro2::Ident) {
        if !matches!(self.execution, Execution::Async) || self.scope.suppressed() {
            return;
        }

        let start = ident.span().start();
        let location = Location::new(self.ctx.relative_path.clone(), start.line, start.column + 1);
        let target = AllowTarget {
            name: NAME,
            code: CODE,
            requires_reason: self.rule.requires_allow_reason(),
        };
        if allow_comment::suppresses(
            self.ctx.content,
            target,
            &[start.line],
            &location,
            &mut self.violations,
        ) {
            return;
        }

        self.violations.push(
            Violation::new(
                CODE,
                NAME,
                self.rule.severity,
                location,
                "`block_on` inside async code blocks the executor thread",
            )
            .with_suggestion(Suggestion::new(
                "Use `.await`, or move the call into `spawn_blocking`",
            )),
        );
    }
}

impl<'ast> Visit<'ast> for BlockOnVisitor<'_> {
    fn visit_item(&mut self, node: &'ast Item) {
        // An item written inside a function does not inherit its execution.
        self.run_as(Execution::Sync, |v| syn::visit::visit_item(v, node));
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        let scope = self.scope.enter_item_mod(&node.attrs);
        syn::visit::visit_item_mod(self, node);
        self.scope.exit(scope);
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        let scope = self.scope.enter_item_impl(&node.attrs);
        syn::visit::visit_item_impl(self, node);
        self.scope.exit(scope);
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        let scope = self.scope.enter_item_fn(&node.attrs);
        self.run_as(Execution::of(&node.sig), |v| {
            syn::visit::visit_item_fn(v, node);
        });
        self.scope.exit(scope);
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        let scope = self.scope.enter_item_fn(&node.attrs);
        self.run_as(Execution::of(&node.sig), |v| {
            syn::visit::visit_impl_item_fn(v, node);
        });
        self.scope.exit(scope);
    }

    fn visit_trait_item_fn(&mut self, node: &'ast TraitItemFn) {
        let scope = self.scope.enter_item_fn(&node.attrs);
        self.run_as(Execution::of(&node.sig), |v| {
            syn::visit::visit_trait_item_fn(v, node);
        });
        self.scope.exit(scope);
    }

    fn visit_expr_async(&mut self, node: &'ast ExprAsync) {
        self.run_as(Execution::Async, |v| syn::visit::visit_expr_async(v, node));
    }

    fn visit_expr_closure(&mut self, node: &'ast ExprClosure) {
        // A closure that is not `async` is handed to `spawn_blocking` or a
        // thread as often as it is called in place, and only the first is
        // visible here.
        let execution = if node.asyncness.is_some() {
            Execution::Async
        } else {
            Execution::Sync
        };
        self.run_as(execution, |v| syn::visit::visit_expr_closure(v, node));
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let Expr::Path(callee) = &*node.func {
            if let Some(segment) = callee.path.segments.last() {
                if segment.ident == BLOCK_ON {
                    self.report(&segment.ident);
                }
            }
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        if node.method == BLOCK_ON {
            self.report(&node.method);
        }
        syn::visit::visit_expr_method_call(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arch_lint_core::test_utils::{check_rule, check_rule_in_test_file};

    fn check_code(code: &str) -> Vec<Violation> {
        check_rule(&NoBlockOnInAsync::new(), code)
    }

    #[test]
    fn test_detects_path_call_and_method_call_in_async_fn() {
        let violations = check_code(
            r"
pub async fn refresh() {
    futures::executor::block_on(load());
    tokio::runtime::Handle::current().block_on(load());
}
",
        );
        assert_eq!(violations.len(), 2, "{violations:#?}");
        assert_eq!(violations[0].code, CODE);
        assert_eq!(violations[0].severity, Severity::Warning);
        assert!(violations[0].message.contains("`block_on` inside async"));
        // At the `block_on` identifier.
        assert_eq!(
            (violations[0].location.line, violations[0].location.column),
            (3, 24)
        );
        assert_eq!(
            (violations[1].location.line, violations[1].location.column),
            (4, 39)
        );
    }

    #[test]
    fn test_detects_in_async_blocks_of_a_sync_fn() {
        let violations = check_code(
            r"
fn start() {
    let a = async { futures::executor::block_on(load()) };
    let b = async move { handle.block_on(load()) };
}
",
        );
        assert_eq!(violations.len(), 2, "{violations:#?}");
    }

    #[test]
    fn test_detects_in_async_method_and_trait_default() {
        let violations = check_code(
            r"
struct S;
impl S {
    async fn run(&self) { handle.block_on(load()); }
}
trait T {
    async fn run(&self) { handle.block_on(load()); }
}
",
        );
        assert_eq!(violations.len(), 2, "{violations:#?}");
    }

    #[test]
    fn test_detects_in_async_closure() {
        let violations = check_code(
            r"
fn start() {
    let f = async || handle.block_on(load());
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    #[test]
    fn test_allows_in_sync_fn() {
        let violations = check_code(
            r"
fn main() {
    futures::executor::block_on(load());
    handle.block_on(load());
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_allows_in_spawn_blocking_closure() {
        let violations = check_code(
            r"
async fn refresh(handle: Handle) {
    tokio::task::spawn_blocking(move || handle.block_on(fut)).await;
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_allows_in_thread_spawn_closure() {
        let violations = check_code(
            r"
async fn refresh(handle: Handle) {
    std::thread::spawn(move || handle.block_on(fut));
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_allows_in_sync_fn_nested_in_async_fn() {
        let violations = check_code(
            r"
async fn refresh() {
    fn helper() { futures::executor::block_on(load()); }
    helper();
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_detects_async_block_inside_a_closure() {
        let violations = check_code(
            r"
fn start() {
    let f = || async { handle.block_on(load()) };
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    #[test]
    fn test_execution_is_restored_after_a_nested_scope() {
        // The `block_on` after the closure is still on the async task.
        let violations = check_code(
            r"
async fn refresh(handle: Handle) {
    let f = move || handle.block_on(a());
    handle.block_on(b());
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 4);
    }

    #[test]
    fn test_item_in_async_fn_does_not_inherit_its_execution() {
        let violations = check_code(
            r"
async fn refresh() {
    struct S;
    impl S {
        fn run(&self) { handle.block_on(load()); }
    }
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_other_method_names_are_not_reported() {
        let violations = check_code(
            r"
async fn refresh() {
    handle.block_in_place(load());
    block(load());
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_comment_suppresses() {
        let violations = check_code(
            r"
async fn refresh() {
    // arch-lint: allow(no-block-on-in-async)
    handle.block_on(load());
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_attribute_on_fn_suppresses() {
        let violations = check_code(
            r"
#[arch_lint::allow(no_block_on_in_async)]
async fn refresh() {
    handle.block_on(load());
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_attribute_on_impl_method_suppresses() {
        let violations = check_code(
            r"
struct S;
impl S {
    #[arch_lint::allow(no_block_on_in_async)]
    async fn run(&self) { handle.block_on(load()); }

    async fn other(&self) { handle.block_on(load()); }
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 7);
    }

    #[test]
    fn test_attribute_on_trait_default_method_suppresses() {
        let violations = check_code(
            r"
trait T {
    #[arch_lint::allow(no_block_on_in_async)]
    async fn run(&self) { handle.block_on(load()); }
}
",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_attribute_on_trait_is_not_read() {
        let violations = check_code(
            r"
#[arch_lint::allow(no_block_on_in_async)]
trait T {
    async fn run(&self) { handle.block_on(load()); }
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }

    #[test]
    fn test_allows_in_test_code_by_default() {
        let violations = check_code(
            r"
#[cfg(test)]
mod tests {
    async fn helper() { handle.block_on(load()); }
}

#[test]
async fn case() { handle.block_on(load()); }
",
        );
        assert!(violations.is_empty(), "{violations:#?}");

        let violations = check_rule_in_test_file(
            &NoBlockOnInAsync::new(),
            "async fn helper() { handle.block_on(load()); }\n",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn test_reports_in_test_code_when_not_allowed() {
        let rule = NoBlockOnInAsync::new().allow_in_tests(false);
        let violations = check_rule(
            &rule,
            r"
#[cfg(test)]
mod tests {
    async fn helper() { handle.block_on(load()); }
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");

        let violations =
            check_rule_in_test_file(&rule, "async fn helper() { handle.block_on(load()); }\n");
        assert_eq!(violations.len(), 1, "{violations:#?}");
    }
}
