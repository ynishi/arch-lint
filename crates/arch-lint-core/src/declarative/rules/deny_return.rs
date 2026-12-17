//! `[[deny-return]]` (ALD012): flags functions whose return type matches the
//! pattern.

use std::sync::Arc;

use crate::context::FileContext;
use crate::declarative::model::{DeclarativeConfig, DenyReturn};
use crate::rule::Rule;
use crate::types::Violation;

use super::{build_violation, render_return_type, walk_items, Decision, Suppressions};

const DENY_RETURN_NAME: &str = "deny-return";
const DENY_RETURN_CODE: &str = "ALD012";

/// A per-file rule that enforces `[[deny-return]]` declarations.
///
/// Flags functions whose normalized return type matches the regex.
pub struct DenyReturnRule {
    config: Arc<DeclarativeConfig>,
}

impl DenyReturnRule {
    /// Creates a new deny-return rule backed by the given config.
    #[must_use]
    pub fn new(config: Arc<DeclarativeConfig>) -> Self {
        Self { config }
    }
}

impl Rule for DenyReturnRule {
    fn name(&self) -> &'static str {
        DENY_RETURN_NAME
    }

    fn code(&self) -> &'static str {
        DENY_RETURN_CODE
    }

    fn description(&self) -> &'static str {
        "Forbid functions to return a matching type"
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        let applicable: Vec<&DenyReturn> = self
            .config
            .deny_returns()
            .iter()
            .filter(|r| {
                self.config
                    .scope_ref_contains(r.scope(), &ctx.relative_path)
            })
            .collect();

        if applicable.is_empty() {
            return vec![];
        }

        let mut scopes = Suppressions::new(
            DENY_RETURN_NAME,
            DENY_RETURN_CODE,
            applicable
                .iter()
                .map(|r| (r.name().to_string(), r.severity())),
        );

        let mut violations = Vec::new();
        walk_items(&ast.items, &mut scopes, &mut |view, scopes| {
            let Some(sig) = view.sig() else {
                return;
            };
            let rendered = render_return_type(sig);
            let is_async = sig.asyncness.is_some();
            for (index, rule) in applicable.iter().enumerate() {
                if !rule.selector().selects(view.is_pub, is_async) || !rule.denies(&rendered) {
                    continue;
                }
                match scopes.decide(index, ctx, DENY_RETURN_CODE, view.span, Some(view.attrs)) {
                    Decision::Suppressed => {}
                    Decision::MissingReason(warning) => violations.push(*warning),
                    Decision::Report => violations.push(build_violation(
                        DENY_RETURN_CODE,
                        rule.name(),
                        rule.severity(),
                        ctx,
                        view.span,
                        format!(
                            "{}: `fn {}` returns `{}`, denied by `{}`",
                            rule.message(),
                            view.name,
                            rendered,
                            rule.pattern().as_str(),
                        ),
                        rule.doc_ref(),
                    )),
                }
            }
        });
        violations
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarative::model::*;
    use crate::types::Severity;

    fn deny_return_rule(pattern: &str, selector: FnSelector) -> DenyReturnRule {
        let config = DeclarativeConfig::builder()
            .deny_returns(vec![DenyReturn::new(
                "no-string-errors".to_string(),
                ScopeRef::Inline(vec![GlobPattern::new("**/*.rs").unwrap()]),
                RegexPattern::new(pattern).unwrap(),
                "No String errors".to_string(),
                None,
                Severity::Error,
            )
            .with_selector(selector)])
            .build()
            .unwrap();
        DenyReturnRule::new(Arc::new(config))
    }

    fn check(rule: &DenyReturnRule, code: &str) -> Vec<Violation> {
        crate::test_utils::check_rule(rule, code)
    }

    fn pub_fns() -> FnSelector {
        FnSelector::new(VisibilityFilter::Pub, None)
    }

    fn any_fns() -> FnSelector {
        FnSelector::new(VisibilityFilter::Any, None)
    }

    fn pub_async_fns() -> FnSelector {
        FnSelector::new(VisibilityFilter::Pub, Some(true))
    }

    const STRING_ERROR: &str = r"^Result<.*,\s*String>$";
    const FIND: &str = "pub fn find() -> Result<User, String> { todo!() }";
    const FIND_OK: &str = "pub fn find() -> Result<User, AppError> { todo!() }";
    const ASYNC_FIND: &str = "pub async fn find() -> Result<User, String> { todo!() }";

    #[test]
    fn deny_return_flags_a_matching_return_type() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        let violations = check(&rule, FIND);

        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].code, DENY_RETURN_CODE);
        assert_eq!(violations[0].location.line, 1);
        assert_eq!(
            violations[0].message,
            "No String errors: `fn find` returns `Result<User, String>`, denied by `^Result<.*,\\s*String>$`"
        );
    }

    #[test]
    fn deny_return_accepts_a_return_type_that_does_not_match() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        assert!(check(&rule, FIND_OK).is_empty());
    }

    #[test]
    fn deny_return_missing_return_type_renders_as_unit() {
        let rule = deny_return_rule(r"^\(\)$", pub_fns());
        let violations = check(&rule, "pub fn run() {}");
        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("returns `()`"));
    }

    #[test]
    fn deny_return_matches_a_reference_written_without_a_space() {
        let rule = deny_return_rule(r"^Result<.*, &'static str>$", pub_fns());
        let code = "pub fn find() -> Result<User, &'static str> { todo!() }";
        let violations = check(&rule, code);

        assert_eq!(violations.len(), 1);
        let message = &violations[0].message;
        assert!(message.contains("returns `Result<User, &'static str>`"));
    }

    #[test]
    fn deny_return_reports_a_type_rustfmt_folded_over_lines() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        let code = "pub fn find() -> Result<\n    User,\n    String,\n> {\n    todo!()\n}";
        let violations = check(&rule, code);

        assert_eq!(violations.len(), 1);
        let message = &violations[0].message;
        assert!(message.contains("returns `Result<User, String>`"));
    }

    #[test]
    fn deny_return_private_fn_skipped_by_default_visibility() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        let code = "fn find() -> Result<User, String> { todo!() }";
        assert!(check(&rule, code).is_empty());
    }

    #[test]
    fn deny_return_any_visibility_checks_private_fn() {
        let rule = deny_return_rule(STRING_ERROR, any_fns());
        let code = "fn find() -> Result<User, String> { todo!() }";
        assert_eq!(check(&rule, code).len(), 1);
    }

    #[test]
    fn deny_return_async_filter_skips_sync_fn() {
        let rule = deny_return_rule(STRING_ERROR, pub_async_fns());
        assert!(check(&rule, FIND).is_empty());
        assert_eq!(check(&rule, ASYNC_FIND).len(), 1);
    }

    #[test]
    fn deny_return_checks_impl_and_trait_methods() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        let code = "struct S;\nimpl S {\n    pub fn go() -> Result<(), String> { todo!() }\n}\npub trait T {\n    fn run() -> Result<(), String>;\n}";
        let violations = check(&rule, code);

        assert_eq!(violations.len(), 2, "{violations:#?}");
        assert_eq!(violations[0].location.line, 3);
        assert_eq!(violations[1].location.line, 6);
    }

    #[test]
    fn deny_return_does_not_enter_function_bodies() {
        let rule = deny_return_rule(STRING_ERROR, pub_fns());
        let code = "pub fn outer() {\n    fn inner() -> Result<(), String> { todo!() }\n}";
        let violations = check(&rule, code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    // ── suppression ──

    fn find_rule() -> DenyReturnRule {
        deny_return_rule(STRING_ERROR, pub_fns())
    }

    #[test]
    fn suppress_attribute_on_the_item() {
        let code = "#[arch_lint::allow(no_string_errors, reason = \"legacy api\")]\npub fn find() -> Result<User, String> { todo!() }";
        let violations = check(&find_rule(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_enclosing_mod() {
        let code = "#[arch_lint::allow(deny_return, reason = \"legacy api\")]\npub mod legacy {\n    pub fn find() -> Result<User, String> { todo!() }\n}";
        let violations = check(&find_rule(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_enclosing_impl() {
        let code = "struct S;\n#[arch_lint::allow(ALD012, reason = \"legacy api\")]\nimpl S {\n    pub fn find() -> Result<User, String> { todo!() }\n}";
        let violations = check(&find_rule(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_comment_by_kind_user_and_code_names() {
        for name in ["deny-return", "no-string-errors", "ALD012"] {
            let code = format!(
                "// arch-lint: allow({name}) reason=\"legacy api\"\npub fn find() -> Result<User, String> {{ todo!() }}"
            );
            let violations = check(&find_rule(), &code);
            assert!(
                violations.is_empty(),
                "allow({name}) should suppress: {violations:#?}"
            );
        }
    }

    #[test]
    fn comment_without_reason_on_error_rule_warns_instead() {
        let code = "// arch-lint: allow(no-string-errors)\npub fn find() -> Result<User, String> { todo!() }";
        let violations = check(&find_rule(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].code, DENY_RETURN_CODE);
        assert!(violations[0].message.contains("missing required reason"));
    }
}
