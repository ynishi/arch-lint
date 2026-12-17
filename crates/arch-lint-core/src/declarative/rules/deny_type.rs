//! `[[deny-type]]` (ALD013): flags fields and parameters whose name and type
//! both match the rule.

use std::sync::Arc;

use syn::ext::IdentExt;

use crate::context::FileContext;
use crate::declarative::model::{DeclarativeConfig, DenyType, TypePosition};
use crate::rule::Rule;
use crate::types::Violation;

use super::{build_violation, render_type, walk_items, Decision, Suppressions};

const DENY_TYPE_NAME: &str = "deny-type";
const DENY_TYPE_CODE: &str = "ALD013";

/// A per-file rule that enforces `[[deny-type]]` declarations.
///
/// Flags a named field of a struct, a union or an enum variant, and a named
/// parameter of a function, whose name and rendered type both match the rule's
/// regexes.
pub struct DenyTypeRule {
    config: Arc<DeclarativeConfig>,
}

impl DenyTypeRule {
    /// Creates a new deny-type rule backed by the given config.
    #[must_use]
    pub fn new(config: Arc<DeclarativeConfig>) -> Self {
        Self { config }
    }
}

impl Rule for DenyTypeRule {
    fn name(&self) -> &'static str {
        DENY_TYPE_NAME
    }

    fn code(&self) -> &'static str {
        DENY_TYPE_CODE
    }

    fn description(&self) -> &'static str {
        "Forbid fields and parameters of a matching name and type"
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        let applicable: Vec<&DenyType> = self
            .config
            .deny_types()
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
            DENY_TYPE_NAME,
            DENY_TYPE_CODE,
            applicable
                .iter()
                .map(|r| (r.name().to_string(), r.severity())),
        );

        let mut violations = Vec::new();
        walk_items(&ast.items, &mut scopes, &mut |view, scopes| {
            for typed in view.typed_names() {
                let name = typed.ident.unraw().to_string();
                let rendered = render_type(typed.ty);
                for (index, rule) in applicable.iter().enumerate() {
                    if !rule.denies(typed.position, &name, &rendered) {
                        continue;
                    }
                    // The attribute is the item's: rustc does not accept one on
                    // a field or a parameter. The comment is on the name's line.
                    let decision = scopes.decide(
                        index,
                        ctx,
                        DENY_TYPE_CODE,
                        typed.ident.span(),
                        Some(view.attrs),
                    );
                    match decision {
                        Decision::Suppressed => {}
                        Decision::MissingReason(warning) => violations.push(*warning),
                        Decision::Report => {
                            let (what, label) = match (typed.position, typed.variant) {
                                (TypePosition::Param, _) => ("parameter", name.clone()),
                                (TypePosition::Field, None) => ("field", name.clone()),
                                (TypePosition::Field, Some(variant)) => {
                                    ("field", format!("{}.{name}", variant.unraw()))
                                }
                            };
                            violations.push(build_violation(
                                DENY_TYPE_CODE,
                                rule.name(),
                                rule.severity(),
                                ctx,
                                typed.ident.span(),
                                format!(
                                    "{}: {what} `{label}` of `{} {}` is `{rendered}`",
                                    rule.message(),
                                    view.kind,
                                    view.name,
                                ),
                                rule.doc_ref(),
                            ));
                        }
                    }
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

    const NAMES: &str = "^(id|kind|mode|status|state)$|_(id|kind|mode|status|state)$";
    const TYPES: &str = "^(Option<)?&?(String|str)>?$";
    const MESSAGE: &str =
        "parse it once at the boundary: an enum for a closed set, a newtype for an id.";

    fn deny_type_rule(on: &[TypePosition]) -> DenyTypeRule {
        let config = DeclarativeConfig::builder()
            .deny_types(vec![DenyType::new(
                "typed-domain-values".to_string(),
                ScopeRef::Inline(vec![GlobPattern::new("**/*.rs").unwrap()]),
                TypedNameMatcher::new(
                    on.to_vec(),
                    RegexPattern::new(NAMES).unwrap(),
                    RegexPattern::new(TYPES).unwrap(),
                )
                .unwrap(),
                MESSAGE.to_string(),
                None,
                Severity::Error,
            )])
            .build()
            .unwrap();
        DenyTypeRule::new(Arc::new(config))
    }

    fn check(rule: &DenyTypeRule, code: &str) -> Vec<Violation> {
        crate::test_utils::check_rule(rule, code)
    }

    fn both() -> DenyTypeRule {
        deny_type_rule(&TypePosition::ALL)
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

    // ── what is reported (#47 Acceptance) ──

    #[test]
    fn reports_a_field_and_a_parameter_that_match_and_keeps_the_rest() {
        let code = "pub struct Job { pub id: String, pub status: String, pub note: String }\n\
                    pub fn find(job_id: &str) {}";
        let violations = check(&both(), code);

        assert_eq!(violations.len(), 3, "{violations:#?}");
        assert_eq!(
            details(&violations),
            [
                "field `id` of `struct Job` is `String`",
                "field `status` of `struct Job` is `String`",
                "parameter `job_id` of `fn find` is `&str`",
            ]
        );
        assert!(violations.iter().all(|v| v.code == DENY_TYPE_CODE));
        assert!(violations.iter().all(|v| v.rule == "typed-domain-values"));
        assert!(violations
            .iter()
            .all(|v| v.message.starts_with(&format!("{MESSAGE}: "))));
        // `id` is at column 22 of line 1, `job_id` at column 13 of line 2.
        assert_eq!(violations[0].location.line, 1);
        assert_eq!(violations[0].location.column, 22);
        assert_eq!(violations[2].location.line, 2);
        assert_eq!(violations[2].location.column, 13);
    }

    #[test]
    fn reports_an_option_of_the_type_but_not_a_domain_type() {
        let code = "pub struct A { pub kind: Option<String> }\npub struct B { pub kind: JobKind }";
        let violations = check(&both(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(
            details(&violations),
            ["field `kind` of `struct A` is `Option<String>`"]
        );
    }

    #[test]
    fn does_not_report_a_tuple_struct() {
        assert!(check(&both(), "struct JobId(String);").is_empty());
    }

    #[test]
    fn on_field_does_not_report_a_parameter() {
        let code = "struct Job { id: String }\nfn find(job_id: &str) {}";
        let violations = check(&deny_type_rule(&[TypePosition::Field]), code);

        assert_eq!(
            details(&violations),
            ["field `id` of `struct Job` is `String`"]
        );
    }

    #[test]
    fn on_param_does_not_report_a_field() {
        let code = "struct Job { id: String }\nfn find(job_id: &str) {}";
        let violations = check(&deny_type_rule(&[TypePosition::Param]), code);

        assert_eq!(
            details(&violations),
            ["parameter `job_id` of `fn find` is `&str`"]
        );
    }

    #[test]
    fn reports_a_field_of_an_enum_variant_with_its_variant() {
        let code = "enum Event {\n    Created { id: String, note: String },\n    Deleted(String),\n    Gone,\n}";
        let violations = check(&both(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(
            details(&violations),
            ["field `Created.id` of `enum Event` is `String`"]
        );
        assert_eq!(violations[0].location.line, 2);
    }

    #[test]
    fn reports_a_field_of_a_union() {
        let violations = check(&both(), "union U { id: String }");
        assert_eq!(
            details(&violations),
            ["field `id` of `union U` is `String`"]
        );
    }

    #[test]
    fn reports_the_parameters_of_impl_and_trait_methods() {
        let code = "struct S;\nimpl S {\n    fn set(&mut self, job_id: String) {}\n}\ntrait T {\n    fn find(&self, state: &str);\n}";
        let violations = check(&both(), code);

        assert_eq!(violations.len(), 2, "{violations:#?}");
        assert_eq!(
            details(&violations),
            [
                "parameter `job_id` of `fn set` is `String`",
                "parameter `state` of `fn find` is `&str`",
            ]
        );
        assert_eq!(violations[0].location.line, 3);
        assert_eq!(violations[1].location.line, 6);
    }

    #[test]
    fn reports_a_type_rustfmt_folded_over_lines_as_one_line() {
        let code = "struct S {\n    status: Option<\n        String,\n    >,\n}";
        let violations = check(&both(), code);
        assert_eq!(
            details(&violations),
            ["field `status` of `struct S` is `Option<String>`"]
        );
    }

    #[test]
    fn compares_a_raw_identifier_by_its_name() {
        let code = "struct S { r#kind: String }\nfn f(r#id: &str) {}";
        let violations = check(&both(), code);
        assert_eq!(
            details(&violations),
            [
                "field `kind` of `struct S` is `String`",
                "parameter `id` of `fn f` is `&str`",
            ]
        );
    }

    #[test]
    fn skips_what_is_not_a_named_typed_value() {
        let code = "struct S;\nimpl S {\n    fn f(&self, (id, kind): (String, String), _: String) {}\n}\nconst ID: &str = \"\";\ntype Id = String;";
        assert!(check(&both(), code).is_empty());
    }

    #[test]
    fn does_not_enter_function_bodies_or_closures() {
        let code = "fn f() {\n    struct S { id: String }\n    fn g(id: String) {}\n    let _h = |id: String| id;\n}";
        let violations = check(&both(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn checks_a_type_the_way_it_is_written() {
        // An alias, a path and a lifetime are compared as they stand.
        let code = "struct S {\n    id: JobId,\n    kind: std::string::String,\n    state: &'static str,\n}";
        assert!(check(&both(), code).is_empty());
    }

    #[test]
    fn checks_test_code_too() {
        let code = "#[cfg(test)]\nmod tests {\n    struct S { id: String }\n}";
        assert_eq!(check(&both(), code).len(), 1);
    }

    // ── suppression ──

    #[test]
    fn suppress_attribute_on_the_item() {
        let code = "#[arch_lint::allow(typed_domain_values, reason = \"legacy row\")]\npub struct Job {\n    pub id: String,\n}";
        let violations = check(&both(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_the_function() {
        let code =
            "#[arch_lint::allow(deny_type, reason = \"legacy api\")]\nfn find(job_id: &str) {}";
        let violations = check(&both(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_attribute_on_enclosing_mod_and_impl() {
        let in_mod = "#[arch_lint::allow(ALD013, reason = \"legacy api\")]\nmod legacy {\n    pub struct Job { pub id: String }\n}";
        let violations = check(&both(), in_mod);
        assert!(violations.is_empty(), "{violations:#?}");

        let in_impl = "struct S;\n#[arch_lint::allow(ALD013, reason = \"legacy api\")]\nimpl S {\n    fn set(&mut self, job_id: String) {}\n}";
        let violations = check(&both(), in_impl);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn suppress_comment_on_the_line_above_the_name() {
        for name in ["deny-type", "typed-domain-values", "ALD013"] {
            let code = format!(
                "pub struct Job {{\n    // arch-lint: allow({name}) reason=\"legacy row\"\n    pub id: String,\n}}"
            );
            let violations = check(&both(), &code);
            assert!(
                violations.is_empty(),
                "allow({name}) should suppress: {violations:#?}"
            );
        }
    }

    #[test]
    fn suppress_comment_on_the_line_of_the_name() {
        let code = "pub struct Job {\n    pub id: String, // arch-lint: allow(deny-type) reason=\"legacy row\"\n}";
        let violations = check(&both(), code);
        assert!(violations.is_empty(), "{violations:#?}");
    }

    #[test]
    fn a_comment_covers_the_name_it_is_next_to_and_not_the_others() {
        let code = "pub struct Job {\n    // arch-lint: allow(deny-type) reason=\"legacy row\"\n    pub id: String,\n    pub status: String,\n}";
        let violations = check(&both(), code);
        assert_eq!(
            details(&violations),
            ["field `status` of `struct Job` is `String`"]
        );
    }

    #[test]
    fn a_comment_above_the_item_does_not_cover_its_fields() {
        let code = "// arch-lint: allow(deny-type) reason=\"legacy row\"\npub struct Job {\n    pub id: String,\n}";
        assert_eq!(check(&both(), code).len(), 1);
    }

    #[test]
    fn comment_without_reason_on_error_rule_warns_instead() {
        let code = "pub struct Job {\n    // arch-lint: allow(deny-type)\n    pub id: String,\n}";
        let violations = check(&both(), code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].code, DENY_TYPE_CODE);
        assert!(violations[0].message.contains("missing required reason"));
    }
}
