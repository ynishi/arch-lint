//! `[[layering]]` (ALD004): expands ordered layers into scope-dependency
//! constraints and checks them with the scope-dep visitor.

use std::sync::Arc;

use crate::context::FileContext;
use crate::declarative::model::{DeclarativeConfig, ScopeDep};
use crate::rule::Rule;
use crate::types::Violation;

use super::scope_dep::ScopeDepVisitor;
use super::Suppressions;

const LAYERING_NAME: &str = "layering";
const LAYERING_CODE: &str = "ALD004";

/// A per-file rule that enforces `[[layering]]` declarations.
///
/// Each layering is expanded into the equivalent [`ScopeDep`] constraints and
/// checked with the same machinery as [`ScopeDepRule`](super::ScopeDepRule),
/// but reported as `ALD004`. A layer may depend on the layers below it;
/// referencing a layer above it — or, with `adjacent_only`, skipping past the
/// next one — is a violation.
pub struct LayeringRule {
    config: Arc<DeclarativeConfig>,
    deps: Vec<ScopeDep>,
}

impl LayeringRule {
    /// Creates a new layering rule backed by the given config.
    #[must_use]
    pub fn new(config: Arc<DeclarativeConfig>) -> Self {
        let deps = config
            .layerings()
            .iter()
            .flat_map(crate::declarative::model::Layering::expand)
            .collect();
        Self { config, deps }
    }
}

impl Rule for LayeringRule {
    fn name(&self) -> &'static str {
        LAYERING_NAME
    }

    fn code(&self) -> &'static str {
        LAYERING_CODE
    }

    fn description(&self) -> &'static str {
        "Enforce ordered layer dependencies"
    }

    fn check(&self, ctx: &FileContext, ast: &syn::File) -> Vec<Violation> {
        let file_scopes = self.config.scopes_for_path(&ctx.relative_path);
        if file_scopes.is_empty() {
            return vec![];
        }

        let applicable: Vec<&ScopeDep> = self
            .deps
            .iter()
            .filter(|dep| file_scopes.contains(&dep.from_scope()))
            .collect();

        if applicable.is_empty() {
            return vec![];
        }

        let scopes = Suppressions::new(
            LAYERING_NAME,
            LAYERING_CODE,
            applicable.iter().map(|d| (d.display_name(), d.severity())),
        );

        let visitor = ScopeDepVisitor::new(ctx, &self.config, applicable, LAYERING_CODE, scopes);
        visitor.run(ast)
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{make_ctx, parse_file};
    use super::*;
    use crate::declarative::model::*;
    use crate::types::Severity;

    fn make_layering_config(adjacent_only: bool) -> Arc<DeclarativeConfig> {
        let scopes = vec![
            Scope::new(
                ScopeName::new("handler").unwrap(),
                vec![GlobPattern::new("src/handler/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("domain").unwrap(),
                vec![GlobPattern::new("src/domain/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let layering = Layering::new(
            Some("clean-arch".to_string()),
            vec![
                ScopeName::new("handler").unwrap(),
                ScopeName::new("domain").unwrap(),
                ScopeName::new("infra").unwrap(),
            ],
            "Layers may only depend downward.".to_string(),
            Some("ARCHITECTURE.md L20".to_string()),
            Severity::Error,
        )
        .unwrap()
        .with_adjacent_only(adjacent_only);

        Arc::new(
            DeclarativeConfig::builder()
                .scopes(scopes)
                .layerings(vec![layering])
                .build()
                .unwrap(),
        )
    }

    #[test]
    fn layering_denies_upward_dependency() {
        let rule = LayeringRule::new(make_layering_config(false));
        let code = "use crate::handler::api::Router;";
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].code, LAYERING_CODE);
        assert_eq!(violations[0].rule, "clean-arch");
        assert!(violations[0].message.contains("scope `infra`"));
        assert!(violations[0].message.contains("scope `handler`"));
        assert_eq!(
            violations[0].doc_ref.as_deref(),
            Some("ARCHITECTURE.md L20")
        );
    }

    #[test]
    fn layering_allows_downward_dependency() {
        let rule = LayeringRule::new(make_layering_config(false));
        let code = "use crate::infra::db::Pool;\nuse crate::domain::entity::User;";
        let ctx = make_ctx("src/handler/api.rs", code);
        let ast = parse_file(code);

        assert!(rule.check(&ctx, &ast).is_empty());
    }

    #[test]
    fn layering_adjacent_only_denies_skipping_a_layer() {
        let rule = LayeringRule::new(make_layering_config(true));
        let code = "use crate::infra::db::Pool;";
        let ctx = make_ctx("src/handler/api.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);

        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("scope `handler`"));
        assert!(violations[0].message.contains("scope `infra`"));
    }

    #[test]
    fn layering_adjacent_only_allows_next_layer() {
        let rule = LayeringRule::new(make_layering_config(true));
        let code = "use crate::domain::entity::User;";
        let ctx = make_ctx("src/handler/api.rs", code);
        let ast = parse_file(code);

        assert!(rule.check(&ctx, &ast).is_empty());
    }

    #[test]
    fn layering_detects_inline_path() {
        let rule = LayeringRule::new(make_layering_config(false));
        let code = "fn f() { crate::handler::api::route(); }";
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].message.contains("crate::handler::api::route"));
    }

    #[test]
    fn layering_check_inline_false_skips_inline_path() {
        let scopes = vec![
            Scope::new(
                ScopeName::new("handler").unwrap(),
                vec![GlobPattern::new("src/handler/**").unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let layering = Layering::new(
            None,
            vec![
                ScopeName::new("handler").unwrap(),
                ScopeName::new("infra").unwrap(),
            ],
            "Layers may only depend downward.".to_string(),
            None,
            Severity::Error,
        )
        .unwrap()
        .with_check_inline(false);
        let config = Arc::new(
            DeclarativeConfig::builder()
                .scopes(scopes)
                .layerings(vec![layering])
                .build()
                .unwrap(),
        );
        let rule = LayeringRule::new(config);
        let code = "use crate::handler::api::Router;\nfn f() { crate::handler::api::route(); }";
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);

        let violations = rule.check(&ctx, &ast);
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].rule, "layering");
    }

    #[test]
    fn layering_skips_file_outside_every_layer() {
        let rule = LayeringRule::new(make_layering_config(false));
        let code = "use crate::handler::api::Router;";
        let ctx = make_ctx("src/util/misc.rs", code);
        let ast = parse_file(code);

        assert!(rule.check(&ctx, &ast).is_empty());
    }

    // ── suppression ──

    fn check_infra(code: &str) -> Vec<Violation> {
        let rule = LayeringRule::new(make_layering_config(false));
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);
        rule.check(&ctx, &ast)
    }

    #[test]
    fn suppress_attribute_on_the_use_item() {
        let code =
            "#[arch_lint::allow(clean_arch, reason = \"wiring\")]\nuse crate::handler::api::Router;";
        assert!(check_infra(code).is_empty());
    }

    #[test]
    fn suppress_attribute_on_enclosing_fn_for_inline_path() {
        let code = "#[arch_lint::allow(layering, reason = \"wiring\")]\nfn wire() {\n    crate::handler::api::route();\n}";
        assert!(check_infra(code).is_empty());
    }

    #[test]
    fn suppress_attribute_on_enclosing_trait() {
        let body = "trait T {\n    fn f() {\n        crate::handler::api::route();\n    }\n}";
        let allowed = format!("#[arch_lint::allow(layering, reason = \"wiring\")]\n{body}");
        assert!(check_infra(&allowed).is_empty(), "{allowed}");

        let violations = check_infra(body);
        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, LAYERING_CODE);
    }

    #[test]
    fn suppress_comment_by_kind_user_and_code_names() {
        for name in ["layering", "clean-arch", "ALD004"] {
            let code = format!(
                "// arch-lint: allow({name}) reason=\"wiring\"\nuse crate::handler::api::Router;"
            );
            assert!(
                check_infra(&code).is_empty(),
                "allow({name}) should suppress the violation"
            );
        }
    }

    #[test]
    fn comment_without_reason_on_error_rule_warns_instead() {
        let code = "// arch-lint: allow(clean-arch)\nuse crate::handler::api::Router;";
        let violations = check_infra(code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].severity, Severity::Warning);
        assert_eq!(violations[0].code, LAYERING_CODE);
        assert_eq!(violations[0].rule, "clean-arch");
        assert!(violations[0].message.contains("missing required reason"));
    }

    // ── inline paths through the names a `use` binds ──

    /// Runs the rule over `src/infra/db.rs` with the layers `handler` (made of
    /// `handler_glob`) above `infra`.
    fn check_handler_above_infra(handler_glob: &str, code: &str) -> Vec<Violation> {
        let scopes = vec![
            Scope::new(
                ScopeName::new("handler").unwrap(),
                vec![GlobPattern::new(handler_glob).unwrap()],
            ),
            Scope::new(
                ScopeName::new("infra").unwrap(),
                vec![GlobPattern::new("src/infra/**").unwrap()],
            ),
        ];
        let layering = Layering::new(
            None,
            vec![
                ScopeName::new("handler").unwrap(),
                ScopeName::new("infra").unwrap(),
            ],
            "Layers may only depend downward.".to_string(),
            None,
            Severity::Error,
        )
        .unwrap();
        let config = Arc::new(
            DeclarativeConfig::builder()
                .scopes(scopes)
                .layerings(vec![layering])
                .build()
                .unwrap(),
        );
        let rule = LayeringRule::new(config);
        let ctx = make_ctx("src/infra/db.rs", code);
        let ast = parse_file(code);
        rule.check(&ctx, &ast)
    }

    const IMPORT_THEN_CALL: &str = "use crate::handler;\nfn f() { handler::api::route(); }";

    /// (a) The scope is narrower than the module imported, so only the inline
    /// path through the imported name reaches it.
    #[test]
    fn layering_follows_an_imported_module_to_a_narrower_layer() {
        let violations = check_handler_above_infra("src/handler/api/**", IMPORT_THEN_CALL);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, LAYERING_CODE);
        assert_eq!(violations[0].location.line, 2);
        assert!(violations[0]
            .message
            .contains("`handler::api::route` (resolves to `crate::handler::api::route`)"));
        assert!(violations[0].message.contains("scope `handler`"));
    }

    /// (d) When the `use` line already reaches the layer it is the one report,
    /// and the name used after it adds none.
    #[test]
    fn layering_reports_the_use_line_only_when_it_reaches_the_layer() {
        let violations = check_handler_above_infra("src/handler/**", IMPORT_THEN_CALL);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].location.line, 1);
        assert!(!violations[0].message.contains("resolves to"));
    }

    /// (L1) A nested `mod` that takes the imported module from its parent with
    /// `use super::` reaches the narrower layer through it, as the parent does.
    #[test]
    fn layering_follows_a_name_a_nested_mod_takes_from_its_parent() {
        let code = "use crate::handler;\nmod m {\n    use super::handler;\n    fn f() { handler::api::route(); }\n}";
        let violations = check_handler_above_infra("src/handler/api/**", code);

        assert_eq!(violations.len(), 1, "{violations:#?}");
        assert_eq!(violations[0].code, LAYERING_CODE);
        assert_eq!(violations[0].location.line, 4);
        assert!(violations[0]
            .message
            .contains("`handler::api::route` (resolves to `crate::handler::api::route`)"));
    }
}
