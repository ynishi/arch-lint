//! Rule to forbid swallowing errors, either by only logging them or by doing
//! nothing at all.
//!
//! # Rationale
//!
//! Catching errors and only logging them (without propagation), or catching
//! them and doing nothing, hides failures and makes debugging difficult.
//! Errors should either be propagated or handled with explicit recovery logic.
//!
//! # Detected Patterns
//!
//! ```ignore
//! // BAD: Error is logged but not propagated
//! if let Err(e) = result {
//!     tracing::error!("Failed: {}", e);
//! }
//!
//! // BAD: Match arm only logs
//! match result {
//!     Ok(v) => v,
//!     Err(e) => {
//!         log::error!("{}", e);
//!         return;
//!     }
//! }
//!
//! // BAD: Error is caught and ignored
//! match result {
//!     Ok(v) => v,
//!     Err(_) => {}
//! }
//!
//! // BAD: Same, with `if let`
//! if let Err(_) = result {}
//! ```
//!
//! An empty handler is a block with nothing in it, `()`, or a block holding
//! only `()`. It is reported only when it catches every error: `Err(_)`,
//! `Err(..)` and `Err(e)` (a lowercase or `_`-prefixed binding), without a
//! guard. A handler that picks one error to ignore, such as
//! `Err(TryRecvError::Empty) => {}` or `Err(e) if e.kind() == NotFound => {}`,
//! says so in the code and is not reported.
//!
//! # Not Detected
//!
//! `if let Err(_) = x && cond`, `while let Err(_) = x`, and anything inside a
//! macro invocation.
//!
//! # Good Patterns
//!
//! ```ignore
//! // GOOD: Error is propagated
//! result?;
//!
//! // GOOD: Error is propagated with context
//! result.map_err(|e| {
//!     tracing::error!("Failed: {}", e);
//!     e
//! })?;
//!
//! // GOOD: Explicit recovery
//! let value = match result {
//!     Ok(v) => v,
//!     Err(e) => {
//!         tracing::warn!("Using fallback: {}", e);
//!         default_value()
//!     }
//! };
//! ```

use crate::allow_comment::{self, AllowTarget};
use arch_lint_core::{FileContext, Location, Rule, Severity, Suggestion, Violation};
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{Expr, ExprIf, ExprMatch, Pat, Stmt};

/// Rule code for no-error-swallowing.
pub const CODE: &str = "AL003";

/// Rule name for no-error-swallowing.
pub const NAME: &str = "no-error-swallowing";

/// Logging macro names to detect.
const LOGGING_MACROS: &[&str] = &[
    "error",
    "warn",
    "info",
    "debug",
    "trace",
    "log::error",
    "log::warn",
    "log::info",
    "log::debug",
    "log::trace",
    "tracing::error",
    "tracing::warn",
    "tracing::info",
    "tracing::debug",
    "tracing::trace",
    "eprintln",
    "println",
];

/// Forbids catching errors without propagating or handling them: a handler
/// that only logs the error, or one that does nothing.
#[derive(Debug, Clone)]
pub struct NoErrorSwallowing {
    /// Custom severity.
    pub severity: Severity,
}

impl Default for NoErrorSwallowing {
    fn default() -> Self {
        Self::new()
    }
}

impl NoErrorSwallowing {
    /// Creates a new rule with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            severity: Severity::Warning,
        }
    }

    /// Sets the severity level.
    #[must_use]
    pub fn severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }
}

impl Rule for NoErrorSwallowing {
    fn name(&self) -> &'static str {
        NAME
    }

    fn code(&self) -> &'static str {
        CODE
    }

    fn description(&self) -> &'static str {
        "Forbids catching errors without propagating or handling them"
    }

    fn default_severity(&self) -> Severity {
        self.severity
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        let mut visitor = ErrorSwallowingVisitor {
            ctx,
            rule: self,
            violations: Vec::new(),
        };

        visitor.visit_file(ast);
        visitor.violations
    }
}

struct ErrorSwallowingVisitor<'a> {
    ctx: &'a FileContext<'a>,
    rule: &'a NoErrorSwallowing,
    violations: Vec<Violation>,
}

/// Message and suggestion for a handler that does nothing, wherever it is.
const IGNORED: (&str, &str) = (
    "Error is caught and ignored",
    "Handle it, propagate it with `?`, or add an allow comment that says why it can be ignored",
);

impl<'ast> Visit<'ast> for ErrorSwallowingVisitor<'_> {
    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        // Check for `if let Err(e) = expr { .. }`
        if let Expr::Let(expr_let) = &*node.cond {
            let handler = Handler {
                pat: &expr_let.pat,
                guarded: false,
                body: HandlerBody::Block(&node.then_branch.stmts),
            };
            if let Some(swallow) = handler.swallow() {
                let (message, suggestion) = match swallow {
                    Swallow::LoggedOnly => (
                        "Error is caught but only logged, not propagated or handled",
                        "Propagate error with `?` or add explicit recovery logic",
                    ),
                    Swallow::Ignored => IGNORED,
                };
                self.report(node.if_token.span, message, suggestion);
            }
        }

        syn::visit::visit_expr_if(self, node);
    }

    fn visit_expr_match(&mut self, node: &'ast ExprMatch) {
        for arm in &node.arms {
            let handler = Handler {
                pat: &arm.pat,
                guarded: arm.guard.is_some(),
                body: HandlerBody::Expr(&arm.body),
            };
            if let Some(swallow) = handler.swallow() {
                let (message, suggestion) = match swallow {
                    Swallow::LoggedOnly => (
                        "Error arm only logs without propagation or recovery",
                        "Return the error or provide fallback value",
                    ),
                    Swallow::Ignored => IGNORED,
                };
                self.report(arm.pat.span(), message, suggestion);
            }
        }

        syn::visit::visit_expr_match(self, node);
    }
}

impl ErrorSwallowingVisitor<'_> {
    /// Reports a violation at `span` unless an allow comment covers its line.
    fn report(&mut self, span: proc_macro2::Span, message: &'static str, suggestion: &'static str) {
        let start = span.start();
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
            Violation::new(CODE, NAME, self.rule.severity, location, message)
                .with_suggestion(Suggestion::new(suggestion)),
        );
    }
}

/// How an `Err` handler lets the error disappear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Swallow {
    /// The handler only logs.
    LoggedOnly,
    /// The handler does nothing.
    Ignored,
}

/// One `if let` or `match` arm, as far as the rule reads it.
struct Handler<'a> {
    /// The pattern the handler is entered on.
    pat: &'a Pat,
    /// Whether the arm has an `if` guard (always `false` for `if let`).
    guarded: bool,
    /// What runs when the pattern matches.
    body: HandlerBody<'a>,
}

/// The code a [`Handler`] runs.
enum HandlerBody<'a> {
    /// The statements of an `if let` block.
    Block(&'a [Stmt]),
    /// The body expression of a `match` arm.
    Expr(&'a Expr),
}

impl Handler<'_> {
    /// How this handler swallows an error; `None` when there is nothing to report.
    ///
    /// This is the one place that decides whether a handler is reported: the
    /// pattern, the guard and the body are all read here.
    fn swallow(&self) -> Option<Swallow> {
        if !is_err_pattern(self.pat) {
            return None;
        }

        let (logs_only, does_nothing) = match self.body {
            HandlerBody::Block(stmts) => (is_only_logging_block(stmts), is_empty_block(stmts)),
            HandlerBody::Expr(expr) => (is_only_logging_expr(expr), is_empty_expr(expr)),
        };

        if logs_only {
            Some(Swallow::LoggedOnly)
        } else if does_nothing && !self.guarded && catches_every_error(self.pat) {
            Some(Swallow::Ignored)
        } else {
            None
        }
    }
}

/// Checks if an `Err(..)` pattern matches every error: `Err(_)`, `Err(..)`, or
/// a binding that starts with a lowercase letter or `_` (`Err(e)`, `Err(_e)`).
///
/// A name that starts with an uppercase letter is not a binding: syn parses a
/// `use`d variant (`Err(Empty)`) or a constant (`Err(TIMEOUT)`) as an
/// identifier pattern too. Those pick one error, so they are not reported.
fn catches_every_error(pat: &Pat) -> bool {
    let Pat::TupleStruct(ts) = pat else {
        return false;
    };
    if ts.elems.len() != 1 {
        return false;
    }
    let Some(inner) = ts.elems.first() else {
        return false;
    };

    match inner {
        Pat::Wild(_) | Pat::Rest(_) => true,
        Pat::Ident(ident) if ident.subpat.is_none() => ident
            .ident
            .to_string()
            .starts_with(|c: char| c == '_' || c.is_lowercase()),
        _ => false,
    }
}

/// Checks if a block does nothing: it has no statements, or only `()`.
fn is_empty_block(stmts: &[Stmt]) -> bool {
    match stmts {
        [] => true,
        [Stmt::Expr(expr, _)] => is_unit(expr),
        _ => false,
    }
}

/// Checks if an expression does nothing: `()`, or a block that does nothing.
fn is_empty_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Block(block) => is_empty_block(&block.block.stmts),
        _ => is_unit(expr),
    }
}

/// Checks if an expression is `()`.
fn is_unit(expr: &Expr) -> bool {
    matches!(expr, Expr::Tuple(t) if t.elems.is_empty())
}

/// Checks if a pattern matches `Err(...)`.
fn is_err_pattern(pat: &Pat) -> bool {
    match pat {
        Pat::TupleStruct(ts) => {
            // Check if the path is just "Err"
            if let Some(segment) = ts.path.segments.last() {
                segment.ident == "Err"
            } else {
                false
            }
        }
        Pat::Ident(ident) => ident.ident == "Err",
        _ => false,
    }
}

/// Checks if a block contains only logging statements.
fn is_only_logging_block(stmts: &[Stmt]) -> bool {
    if stmts.is_empty() {
        return false;
    }

    for stmt in stmts {
        match stmt {
            Stmt::Expr(expr, _) => {
                if !is_logging_expr(expr) && !is_return_unit(expr) {
                    return false;
                }
            }
            Stmt::Local(local) => {
                // Local bindings are generally OK in error handlers
                if let Some(init) = &local.init {
                    if !is_logging_expr(&init.expr) {
                        return false;
                    }
                }
            }
            Stmt::Macro(stmt_macro) => {
                if !is_logging_macro(&stmt_macro.mac) {
                    return false;
                }
            }
            Stmt::Item(_) => return false,
        }
    }

    // Must have at least one logging statement
    stmts
        .iter()
        .any(|s| matches!(s, Stmt::Macro(m) if is_logging_macro(&m.mac)))
}

/// Checks if an expression is only logging.
fn is_only_logging_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Block(block) => is_only_logging_block(&block.block.stmts),
        Expr::Macro(m) => is_logging_macro(&m.mac),
        _ => false,
    }
}

/// Checks if an expression is a logging call.
fn is_logging_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Macro(m) => is_logging_macro(&m.mac),
        Expr::Block(block) => block.block.stmts.iter().all(|s| {
            matches!(s, Stmt::Expr(e, _) if is_logging_expr(e))
                || matches!(s, Stmt::Macro(m) if is_logging_macro(&m.mac))
        }),
        _ => false,
    }
}

/// Checks if expression is `return` or `return ()`.
fn is_return_unit(expr: &Expr) -> bool {
    match expr {
        Expr::Return(ret) => match &ret.expr {
            None => true,
            Some(e) => matches!(&**e, Expr::Tuple(t) if t.elems.is_empty()),
        },
        _ => false,
    }
}

/// Checks if a macro is a logging macro.
fn is_logging_macro(mac: &syn::Macro) -> bool {
    // Get the path segments
    let segments: Vec<_> = mac
        .path
        .segments
        .iter()
        .map(|s| s.ident.to_string())
        .collect();
    let path_str = segments.join("::");

    // Check against known logging macros
    LOGGING_MACROS.iter().any(|&name| {
        path_str == name
            || path_str.ends_with(&format!("::{name}"))
            || segments.last().map(String::as_str) == Some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use arch_lint_core::test_utils::check_rule;

    fn check_code(code: &str) -> Vec<Violation> {
        check_rule(&NoErrorSwallowing::new(), code)
    }

    #[test]
    fn test_detects_if_let_err_with_logging() {
        let violations = check_code(
            r#"
fn foo() {
    if let Err(e) = do_something() {
        tracing::error!("Failed: {}", e);
    }
}
"#,
        );
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].code, CODE);
    }

    #[test]
    fn test_allows_error_propagation() {
        let violations = check_code(
            r#"
fn foo() -> Result<(), Error> {
    do_something()?;
    Ok(())
}
"#,
        );
        assert!(violations.is_empty());
    }

    #[test]
    fn test_allows_with_comment() {
        let violations = check_code(
            r#"
fn foo() {
    // arch-lint: allow(no-error-swallowing)
    if let Err(e) = do_something() {
        tracing::error!("Failed: {}", e);
    }
}
"#,
        );
        assert!(violations.is_empty());
    }

    // ── Handlers that do nothing ──

    /// Checks `arm` as the `Err` arm of a `match` in a function.
    fn check_arm(arm: &str) -> Vec<Violation> {
        check_code(&format!(
            r"
fn foo() {{
    match save() {{
        Ok(v) => v,
        {arm}
    }}
}}
"
        ))
    }

    fn assert_ignored(violations: &[Violation]) {
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].code, CODE);
        assert_eq!(violations[0].message, "Error is caught and ignored");
    }

    #[test]
    fn detects_empty_block_arm() {
        assert_ignored(&check_arm("Err(_) => {}"));
    }

    #[test]
    fn detects_unit_arm() {
        assert_ignored(&check_arm("Err(_) => (),"));
    }

    #[test]
    fn detects_binding_arm_with_empty_block() {
        assert_ignored(&check_arm("Err(e) => {}"));
    }

    #[test]
    fn detects_block_holding_only_unit() {
        assert_ignored(&check_arm("Err(_) => { () }"));
    }

    #[test]
    fn detects_empty_if_let() {
        let violations = check_code(
            r"
fn foo() {
    if let Err(_) = save() {}
}
",
        );
        assert_ignored(&violations);
    }

    #[test]
    fn detects_empty_if_let_with_else() {
        let violations = check_code(
            r"
fn foo() {
    if let Err(_) = save() {} else { done(); }
}
",
        );
        assert_ignored(&violations);
    }

    #[test]
    fn ignored_suggestion_names_the_way_out() {
        let violations = check_arm("Err(_) => {}");
        let suggestion = violations[0].suggestion.as_ref().expect("has a suggestion");
        assert!(suggestion
            .message
            .starts_with("Handle it, propagate it with `?`"));
        assert_eq!(suggestion.message, IGNORED.1);
    }

    #[test]
    fn logged_message_is_unchanged() {
        let violations = check_arm("Err(e) => { tracing::error!(\"{}\", e); }");
        assert_eq!(violations.len(), 1);
        assert_eq!(
            violations[0].message,
            "Error arm only logs without propagation or recovery"
        );
    }

    #[test]
    fn allows_arm_that_picks_a_path_error() {
        assert!(check_arm("Err(TryRecvError::Empty) => {}").is_empty());
    }

    #[test]
    fn allows_arm_that_picks_a_used_variant() {
        assert!(check_arm("Err(Empty) => {}").is_empty());
    }

    #[test]
    fn allows_arm_that_picks_a_constant() {
        assert!(check_arm("Err(TIMEOUT) => {}").is_empty());
    }

    #[test]
    fn allows_guarded_arm() {
        assert!(check_arm("Err(e) if cond(&e) => {}").is_empty());
    }

    #[test]
    fn allows_arm_that_returns() {
        assert!(check_arm("Err(_) => return,").is_empty());
    }

    #[test]
    fn allows_arm_that_does_something() {
        assert!(check_arm("Err(_) => count += 1,").is_empty());
    }

    #[test]
    fn allows_if_let_ok() {
        let violations = check_code(
            r"
fn foo() {
    if let Ok(x) = f() {
        use_it(x);
    }
}
",
        );
        assert!(violations.is_empty());
    }

    #[test]
    fn allows_empty_ok_arm() {
        let violations = check_code(
            r"
fn foo() {
    match save() {
        Ok(_) => {}
        Err(e) => return Err(e),
    }
}
",
        );
        assert!(violations.is_empty());
    }

    #[test]
    fn allows_empty_arm_with_comment_and_reason() {
        let violations = check_code(
            r#"
fn foo() {
    match save() {
        Ok(v) => v,
        // arch-lint: allow(no-error-swallowing) reason="best effort cleanup"
        Err(_) => {}
    }
}
"#,
        );
        assert!(violations.is_empty());
    }

    #[test]
    fn error_severity_requires_a_reason_on_the_comment() {
        let rule = NoErrorSwallowing::new().severity(Severity::Error);
        let violations = check_rule(
            &rule,
            r"
fn foo() {
    match save() {
        Ok(v) => v,
        // arch-lint: allow(no-error-swallowing)
        Err(_) => {}
    }
}
",
        );
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(
            violations[0].message,
            "Allow directive for 'no-error-swallowing' is missing required reason"
        );
        assert_eq!(
            (violations[0].location.line, violations[0].location.column),
            (6, 9)
        );

        let violations = check_rule(
            &rule,
            r#"
fn foo() {
    match save() {
        Ok(v) => v,
        // arch-lint: allow(no-error-swallowing) reason="best effort cleanup"
        Err(_) => {}
    }
}
"#,
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }
}
