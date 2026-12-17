//! `[[deny-call]]` (ALD014): flags calls of a listed macro or method, matched
//! by name alone.

use std::sync::Arc;

use syn::ext::IdentExt;
use syn::visit::Visit;

use crate::context::FileContext;
use crate::declarative::model::{CallKind, DeclarativeConfig, DenyCall};
use crate::rule::Rule;
use crate::types::Violation;

use super::allow_scope::ItemScope;
use super::{build_violation, Decision, Suppressions};

const DENY_CALL_NAME: &str = "deny-call";
const DENY_CALL_CODE: &str = "ALD014";

/// A per-file rule that enforces `[[deny-call]]` declarations.
///
/// Flags a macro invocation whose path ends in a listed name, and a method call
/// whose method is a listed name. Nothing else about the call is known from the
/// source: the receiver's type is not, so a method of that name on any type is
/// flagged; and the tokens inside a macro are not read, so a call written in
/// its arguments is not seen.
pub struct DenyCallRule {
    config: Arc<DeclarativeConfig>,
}

impl DenyCallRule {
    /// Creates a new deny-call rule backed by the given config.
    #[must_use]
    pub fn new(config: Arc<DeclarativeConfig>) -> Self {
        Self { config }
    }
}

impl Rule for DenyCallRule {
    fn name(&self) -> &'static str {
        DENY_CALL_NAME
    }

    fn code(&self) -> &'static str {
        DENY_CALL_CODE
    }

    fn description(&self) -> &'static str {
        "Forbid calls of listed macros and methods, matched by name"
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        let applicable: Vec<&DenyCall> = self
            .config
            .deny_calls()
            .iter()
            .filter(|r| {
                self.config
                    .scope_ref_contains(r.scope(), &ctx.relative_path)
            })
            .collect();

        if applicable.is_empty() {
            return vec![];
        }

        let scopes = Suppressions::new(
            DENY_CALL_NAME,
            DENY_CALL_CODE,
            applicable
                .iter()
                .map(|r| (r.name().to_string(), r.severity())),
        );

        let mut visitor = DenyCallVisitor {
            ctx,
            applicable,
            scopes,
            violations: Vec::new(),
        };
        visitor.visit_file(ast);
        visitor.violations
    }
}

struct DenyCallVisitor<'a> {
    ctx: &'a FileContext<'a>,
    applicable: Vec<&'a DenyCall>,
    scopes: Suppressions,
    violations: Vec<Violation>,
}

impl DenyCallVisitor<'_> {
    /// Reports a call of `ident`, of the given kind, to each rule that denies
    /// it and that no allow directive covers.
    ///
    /// The attributes of the item the call is in are not passed to `decide`:
    /// the items that cover it are the ones `ItemScope::of` opens, and a method
    /// opens none.
    fn check_call(&mut self, kind: CallKind, ident: &syn::Ident) {
        let name = ident.unraw().to_string();
        for (index, rule) in self.applicable.iter().enumerate() {
            if !rule.denies(kind, &name) {
                continue;
            }
            match self
                .scopes
                .decide(index, self.ctx, DENY_CALL_CODE, ident.span(), None)
            {
                Decision::Suppressed => {}
                Decision::MissingReason(warning) => self.violations.push(*warning),
                Decision::Report => {
                    let call = match kind {
                        CallKind::Macro => format!("`{name}!`"),
                        CallKind::Method => format!("`.{name}()`"),
                    };
                    self.violations.push(build_violation(
                        DENY_CALL_CODE,
                        rule.name(),
                        rule.severity(),
                        self.ctx,
                        ident.span(),
                        format!("{}: {call}", rule.message()),
                        rule.doc_ref(),
                    ));
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for DenyCallVisitor<'_> {
    /// Every item passes through here, so the scope of the ones `ItemScope::of`
    /// answers for is opened and left in one place.
    fn visit_item(&mut self, node: &'ast syn::Item) {
        let Some(scope) = ItemScope::of(node) else {
            syn::visit::visit_item(self, node);
            return;
        };
        let mark = self.scopes.enter(&scope);
        syn::visit::visit_item(self, node);
        self.scopes.exit(mark);
    }

    /// Every macro invocation passes through here, whether it stands for an
    /// expression, a statement, an item, a type or a pattern. It is reported at
    /// the last segment of its path.
    fn visit_macro(&mut self, node: &'ast syn::Macro) {
        if let Some(segment) = node.path.segments.last() {
            self.check_call(CallKind::Macro, &segment.ident);
        }
        syn::visit::visit_macro(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        self.check_call(CallKind::Method, &node.method);
        syn::visit::visit_expr_method_call(self, node);
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{make_ctx, parse_file};
    use super::*;
    use crate::declarative::model::*;
    use crate::types::Severity;

    const MESSAGE: &str = "The domain does not print or block.";

    fn names(values: &[&str]) -> Vec<CallName> {
        values.iter().map(|v| CallName::new(v).unwrap()).collect()
    }

    fn rule_in(glob: &str, macros: &[&str], methods: &[&str]) -> DenyCallRule {
        let deny_call = DenyCall::new(
            "domain-is-silent".to_string(),
            ScopeRef::Inline(vec![GlobPattern::new(glob).unwrap()]),
            names(macros),
            names(methods),
            MESSAGE.to_string(),
            None,
            Severity::Error,
        )
        .unwrap();
        let config = DeclarativeConfig::builder()
            .deny_calls(vec![deny_call])
            .build()
            .unwrap();
        DenyCallRule::new(Arc::new(config))
    }

    /// The rule of #52: `println`, `eprintln` and `dbg`, and `block_on`.
    fn silent() -> DenyCallRule {
        rule_in("**/*.rs", &["println", "eprintln", "dbg"], &["block_on"])
    }

    fn check(rule: &DenyCallRule, code: &str) -> Vec<Violation> {
        crate::test_utils::check_rule(rule, code)
    }

    /// The message of each violation, minus the rule's own message.
    fn details(violations: &[Violation]) -> Vec<&str> {
        violations
            .iter()
            .map(|v| {
                v.message
                    .strip_prefix(&format!("{MESSAGE}: "))
                    .unwrap_or(&v.message)
            })
            .collect()
    }

    /// The (line, column) of each violation.
    fn places(violations: &[Violation]) -> Vec<(usize, usize)> {
        violations
            .iter()
            .map(|v| (v.location.line, v.location.column))
            .collect()
    }

    // ── what is reported (#52 Acceptance) ──

    #[test]
    fn reports_a_macro_at_its_name_whatever_its_path_and_position() {
        let code =
            "fn f() {\n    println!(\"x\");\n    std::println!(\"x\");\n    let v = dbg!(1);\n}";
        let violations = check(&silent(), code);

        assert_eq!(violations.len(), 3, "{violations:#?}");
        assert_eq!(details(&violations), ["`println!`", "`println!`", "`dbg!`"]);
        assert!(violations.iter().all(|v| v.code == DENY_CALL_CODE));
        assert!(violations.iter().all(|v| v.rule == "domain-is-silent"));
        assert!(violations
            .iter()
            .all(|v| v.message.starts_with(&format!("{MESSAGE}: "))));
        // `std::println` is reported at `println`, the last segment of its path.
        assert_eq!(places(&violations), [(2, 5), (3, 10), (4, 13)]);
    }

    #[test]
    fn reports_a_method_call_at_the_method_name() {
        let code = "fn f(handle: H) {\n    handle.block_on(fut);\n}";
        let violations = check(&silent(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(details(&violations), ["`.block_on()`"]);
        assert_eq!(places(&violations), [(2, 12)]);
    }

    #[test]
    fn reports_a_macro_in_an_item_a_type_and_a_pattern() {
        let rule = rule_in("**/*.rs", &["gen_items", "gen_ty", "gen_pat"], &[]);
        let code = "gen_items! { struct S; }\nfn f(x: u8) {\n    let a: gen_ty!() = x;\n    let gen_pat!() = x;\n}";
        let violations = check(&rule, code);

        assert_eq!(
            details(&violations),
            ["`gen_items!`", "`gen_ty!`", "`gen_pat!`"]
        );
    }

    #[test]
    fn reports_a_macro_and_a_method_in_trait_and_impl_bodies() {
        let code = "trait T {\n    fn a(&self) { println!(\"x\"); }\n}\nstruct S;\nimpl S {\n    fn b(&self) { self.h.block_on(f); }\n}";
        let violations = check(&silent(), code);

        assert_eq!(details(&violations), ["`println!`", "`.block_on()`"]);
    }

    #[test]
    fn reports_each_call_of_a_chain() {
        let violations = check(
            &rule_in("**/*.rs", &[], &["unwrap"]),
            "fn f() { a.unwrap().unwrap(); }",
        );

        assert_eq!(violations.len(), 2, "{violations:#?}");
        let mut columns: Vec<usize> = violations.iter().map(|v| v.location.column).collect();
        columns.sort_unstable();
        assert_eq!(columns, [12, 21]);
    }

    #[test]
    fn reports_a_method_called_with_a_turbofish_and_in_a_closure() {
        let rule = rule_in("**/*.rs", &[], &["collect", "block_on"]);
        let code =
            "fn f() {\n    let v = it.collect::<Vec<_>>();\n    let g = || h.block_on(fut);\n}";
        let violations = check(&rule, code);

        assert_eq!(details(&violations), ["`.collect()`", "`.block_on()`"]);
    }

    #[test]
    fn reports_a_call_in_a_function_nested_in_a_function() {
        let code = "fn outer() {\n    fn inner() { println!(\"x\"); }\n}";
        assert_eq!(check(&silent(), code).len(), 1);
    }

    #[test]
    fn a_rule_with_only_one_list_ignores_the_other_kind() {
        let macros_only = rule_in("**/*.rs", &["println"], &[]);
        let methods_only = rule_in("**/*.rs", &[], &["println"]);
        let code = "fn f() { println!(\"x\"); h.println(); }";

        assert_eq!(
            details(&check(&macros_only, code)),
            ["`println!`"],
            "a macro list does not match a method"
        );
        assert_eq!(
            details(&check(&methods_only, code)),
            ["`.println()`"],
            "a method list does not match a macro"
        );
    }

    #[test]
    fn compares_a_raw_identifier_by_its_name() {
        let rule = rule_in("**/*.rs", &[], &["try"]);
        let violations = check(&rule, "fn f() { x.r#try(); }");
        assert_eq!(details(&violations), ["`.try()`"]);
    }

    #[test]
    fn does_not_report_another_name() {
        let code = "fn f() { print_all!(); h.block_on_all(); h.not_block_on(); format!(\"x\"); }";
        assert!(check(&silent(), code).is_empty());
    }

    // ── what is not seen ──

    #[test]
    fn does_not_see_a_call_written_in_a_macros_arguments() {
        let rule = rule_in("**/*.rs", &["dbg"], &["unwrap"]);
        let violations = check(
            &rule,
            "fn f() { assert_eq!(a.unwrap(), 1); log!(dbg!(x)); }",
        );
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn does_not_report_a_function_path_or_a_renamed_macro() {
        // A path is `[[restrict-use]]`'s: only the call syntax is read here.
        let code =
            "use std::println as p;\nfn f() {\n    Handle::block_on(&h, fut);\n    p!(\"x\");\n}";
        let violations = check(&silent(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn reports_a_method_of_that_name_on_any_type() {
        let code = "fn f() { runtime.block_on(a); handle.block_on(b); }";
        assert_eq!(check(&silent(), code).len(), 2);
    }

    #[test]
    fn does_not_report_a_macro_definition_or_an_attribute() {
        let code = "macro_rules! println { () => {}; }\n#[derive(Debug)]\n#[cfg(feature = \"dbg\")]\nstruct S;";
        assert!(check(&silent(), code).is_empty());
    }

    // ── scope ──

    #[test]
    fn reports_only_the_files_of_its_scope() {
        let rule = rule_in("src/domain/**", &["println"], &["block_on"]);
        let code = "fn f() { println!(\"x\"); h.block_on(fut); }";
        let ast = parse_file(code);

        let inside = rule.check(&make_ctx("src/domain/user.rs", code), &ast);
        assert_eq!(inside.len(), 2, "{inside:#?}");

        let outside = rule.check(&make_ctx("src/infra/db.rs", code), &ast);
        assert!(outside.is_empty(), "{outside:#?}");
    }

    #[test]
    fn checks_test_code_too() {
        let in_mod = "#[cfg(test)]\nmod tests {\n    fn t() { println!(\"x\"); }\n}";
        assert_eq!(check(&silent(), in_mod).len(), 1);

        let in_fn = "#[test]\nfn t() { h.block_on(fut); }";
        assert_eq!(check(&silent(), in_fn).len(), 1);
    }

    // ── suppression ──

    #[test]
    fn suppress_attribute_on_a_free_function() {
        let code = "#[arch_lint::allow(domain_is_silent, reason = \"cli entry\")]\nfn main() { println!(\"x\"); h.block_on(fut); }";
        let violations = check(&silent(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_an_enclosing_mod() {
        let code = "#[arch_lint::allow(deny_call, reason = \"cli\")]\nmod cli {\n    fn run() { println!(\"x\"); }\n}";
        let violations = check(&silent(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_an_impl_and_a_trait() {
        let in_impl = "struct S;\n#[arch_lint::allow(ALD014, reason = \"cli\")]\nimpl S {\n    fn run(&self) { println!(\"x\"); }\n}";
        let violations = check(&silent(), in_impl);
        assert!(violations.is_empty(), "{violations:#?}");

        let in_trait = "#[arch_lint::allow(ALD014, reason = \"cli\")]\ntrait T {\n    fn run(&self) { h.block_on(fut); }\n}";
        let violations = check(&silent(), in_trait);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn an_attribute_on_a_method_does_not_suppress() {
        let code = "struct S;\nimpl S {\n    #[arch_lint::allow(domain_is_silent, reason = \"cli\")]\n    fn run(&self) { println!(\"x\"); }\n}\ntrait T {\n    #[arch_lint::allow(domain_is_silent, reason = \"cli\")]\n    fn go(&self) { h.block_on(fut); }\n}";
        let violations = check(&silent(), code);

        assert_eq!(violations.len(), 2, "{violations:#?}");
        assert_eq!(details(&violations), ["`println!`", "`.block_on()`"]);
    }

    #[test]
    fn suppress_comment_on_the_line_of_the_call_or_above_it() {
        for name in ["deny-call", "domain-is-silent", "ALD014"] {
            let above = format!(
                "fn f() {{\n    // arch-lint: allow({name}) reason=\"cli\"\n    println!(\"x\");\n}}"
            );
            let violations = check(&silent(), &above);
            assert!(
                violations.is_empty(),
                "allow({name}) above should suppress: {violations:#?}"
            );

            let same_line = format!(
                "fn f() {{\n    h.block_on(fut); // arch-lint: allow({name}) reason=\"cli\"\n}}"
            );
            let violations = check(&silent(), &same_line);
            assert!(
                violations.is_empty(),
                "allow({name}) on the line should suppress: {violations:#?}"
            );
        }
    }

    #[test]
    fn a_comment_covers_the_line_it_is_next_to_and_not_the_others() {
        let code = "fn f() {\n    // arch-lint: allow(deny-call) reason=\"cli\"\n    println!(\"x\");\n\n    dbg!(1);\n}";
        let violations = check(&silent(), code);

        assert_eq!(details(&violations), ["`dbg!`"]);
    }

    #[test]
    fn comment_without_reason_on_error_rule_warns_instead() {
        let code = "fn f() {\n    // arch-lint: allow(deny-call)\n    println!(\"x\");\n}";
        let violations = check(&silent(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].code, DENY_CALL_CODE);
        assert!(violations[0].message.contains("missing required reason"));
    }
}
