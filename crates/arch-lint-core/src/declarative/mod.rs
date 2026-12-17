//! Declarative architecture rules driven by TOML configuration.
//!
//! This module provides a scope-based model for defining architecture
//! constraints without writing Rust rule code.
//!
//! Sections: `[[scopes]]`, `[[restrict-use]]` (ALD001), `[[require-use]]`
//! (ALD002), `[[deny-scope-dep]]` (ALD003), `[[layering]]` (ALD004),
//! `[[deny-attr]]` (ALD005), `[[require-attr]]` (ALD006), `[[naming]]`
//! (ALD007), `[[require-return]]` (ALD008), `[[acyclic]]` (ALD009),
//! `[[independent]]` (ALD010), `[[allow-dep]]` (ALD011), `[[deny-return]]`
//! (ALD012), `[[deny-type]]` (ALD013) and `[[deny-call]]` (ALD014).
//!
//! # Architecture
//!
//! ```text
//! TOML text
//!   ↓ serde (DTO layer)
//! config_dto types
//!   ↓ validate + convert                  load_config_from_toml()
//! DeclarativeConfig (pure domain model)
//!   ↓ create_rules()          ↓ create_project_rules()   ↓ Analyzer (per-file pass)
//! Vec<RuleBox>               Vec<ProjectRuleBox>        graph::ScopeGraph → ProjectContext
//! ```
//!
//! [`load_rules_from_toml`](crate::declarative::load_rules_from_toml) is the
//! one-call form of the left column. The middle column is `[[acyclic]]`
//! (ALD009), `[[independent]]` (ALD010) and `[[allow-dep]]` (ALD011), the
//! three rule kinds that run once per project rather than once per file —
//! [`create_project_rules_shared`](crate::declarative::create_project_rules_shared)
//! builds them the same way
//! [`create_rules_shared`](crate::declarative::create_rules_shared) builds
//! the per-file rules. The right column is the
//! scope dependency graph ([`graph`](crate::declarative::graph)): the
//! analyzer gets the same
//! [`model::DeclarativeConfig`](crate::declarative::model::DeclarativeConfig)
//! through [`AnalyzerBuilder::declarative`](crate::AnalyzerBuilder::declarative),
//! collects scope-crossing references while it runs the per-file rules, and
//! hands the graph to the project rules through
//! [`ProjectContext::scope_graph`](crate::ProjectContext::scope_graph) — which
//! is what the middle column reads.

use std::sync::Arc;

pub mod config_dto;
pub mod graph;
pub mod loader;
pub mod model;
pub mod rules;

/// Errors from parsing TOML and loading declarative rules.
#[derive(Debug, thiserror::Error)]
pub enum LoadRulesError {
    /// TOML deserialization failed.
    #[error("TOML parse error: {0}")]
    Toml(#[from] toml::de::Error),

    /// Domain model validation failed.
    #[error("{0}")]
    Load(#[from] loader::LoadError),
}

/// Parses TOML content into a validated [`model::DeclarativeConfig`].
///
/// A document without declarative sections yields an empty config (no
/// scopes, no rules). This is the entry point for callers that need the
/// config itself, to build rules with [`create_rules_shared`] and to hand the
/// same instance to [`AnalyzerBuilder::declarative`](crate::AnalyzerBuilder::declarative).
///
/// # Errors
///
/// Returns an error if TOML parsing or model validation fails.
pub fn load_config_from_toml(content: &str) -> Result<model::DeclarativeConfig, LoadRulesError> {
    let dto: config_dto::DeclarativeConfigDto = toml::from_str(content)?;
    Ok(loader::load(dto)?)
}

/// Parses TOML content and creates all applicable declarative rules.
///
/// Returns `Ok(vec![])` if no declarative sections are present.
///
/// # Errors
///
/// Returns an error if TOML parsing or model validation fails.
pub fn load_rules_from_toml(content: &str) -> Result<Vec<crate::rule::RuleBox>, LoadRulesError> {
    Ok(create_rules(load_config_from_toml(content)?))
}

/// Creates all declarative rules from a validated [`model::DeclarativeConfig`].
///
/// Returns an empty vec if no declarative rules are defined. Use
/// [`create_rules_shared`] when the config is also needed elsewhere.
#[must_use]
pub fn create_rules(config: model::DeclarativeConfig) -> Vec<crate::rule::RuleBox> {
    create_rules_shared(&Arc::new(config))
}

/// Creates all declarative rules from a shared [`model::DeclarativeConfig`].
///
/// The rules keep a clone of the `Arc`, so the caller can hand the same
/// config to the analyzer for scope-graph collection without copying it.
/// Returns an empty vec if no declarative rules are defined.
#[must_use]
pub fn create_rules_shared(config: &Arc<model::DeclarativeConfig>) -> Vec<crate::rule::RuleBox> {
    if config.is_empty() {
        return vec![];
    }

    let config = Arc::clone(config);
    let mut result: Vec<crate::rule::RuleBox> = Vec::new();

    if !config.restrict_uses().is_empty() {
        result.push(Box::new(rules::RestrictUseRule::new(Arc::clone(&config))));
    }
    if !config.require_uses().is_empty() {
        result.push(Box::new(rules::RequireUseRule::new(Arc::clone(&config))));
    }
    if !config.scope_deps().is_empty() {
        result.push(Box::new(rules::ScopeDepRule::new(Arc::clone(&config))));
    }
    if !config.layerings().is_empty() {
        result.push(Box::new(rules::LayeringRule::new(Arc::clone(&config))));
    }
    if !config.deny_attrs().is_empty() {
        result.push(Box::new(rules::DenyAttrRule::new(Arc::clone(&config))));
    }
    if !config.require_attrs().is_empty() {
        result.push(Box::new(rules::RequireAttrRule::new(Arc::clone(&config))));
    }
    if !config.namings().is_empty() {
        result.push(Box::new(rules::NamingRule::new(Arc::clone(&config))));
    }
    if !config.require_returns().is_empty() {
        result.push(Box::new(rules::RequireReturnRule::new(Arc::clone(&config))));
    }
    if !config.deny_returns().is_empty() {
        result.push(Box::new(rules::DenyReturnRule::new(Arc::clone(&config))));
    }
    if !config.deny_types().is_empty() {
        result.push(Box::new(rules::DenyTypeRule::new(Arc::clone(&config))));
    }
    if !config.deny_calls().is_empty() {
        result.push(Box::new(rules::DenyCallRule::new(config)));
    }

    result
}

/// Creates all project-wide declarative rules from a validated
/// [`model::DeclarativeConfig`].
///
/// Returns an empty vec if no `[[acyclic]]`, `[[independent]]` or
/// `[[allow-dep]]` blocks are defined. Use [`create_project_rules_shared`]
/// when the config is also needed elsewhere (for example, to hand the same
/// instance to
/// [`AnalyzerBuilder::declarative`](crate::AnalyzerBuilder::declarative), so
/// the analyzer collects the [`graph::ScopeGraph`] these rules read).
#[must_use]
pub fn create_project_rules(config: model::DeclarativeConfig) -> Vec<crate::rule::ProjectRuleBox> {
    create_project_rules_shared(&Arc::new(config))
}

/// Creates all project-wide declarative rules from a shared
/// [`model::DeclarativeConfig`].
///
/// The rules keep a clone of the `Arc`, so the caller can hand the same
/// config to the analyzer for scope-graph collection without copying it.
/// Returns an empty vec if no `[[acyclic]]`, `[[independent]]` or
/// `[[allow-dep]]` blocks are defined.
#[must_use]
pub fn create_project_rules_shared(
    config: &Arc<model::DeclarativeConfig>,
) -> Vec<crate::rule::ProjectRuleBox> {
    if config.is_empty() {
        return vec![];
    }

    let mut result: Vec<crate::rule::ProjectRuleBox> = Vec::new();

    if !config.acyclics().is_empty() {
        result.push(Box::new(rules::AcyclicRule::new(Arc::clone(config))));
    }
    if !config.independents().is_empty() {
        result.push(Box::new(rules::IndependentRule::new(Arc::clone(config))));
    }
    if !config.allow_deps().is_empty() {
        result.push(Box::new(rules::AllowDepRule::new(Arc::clone(config))));
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarative::model::{Acyclic, GlobPattern, Scope, ScopeName};
    use crate::types::Severity;

    #[test]
    fn create_rules_shared_builds_the_return_type_rules() {
        use crate::declarative::model::{DenyReturn, RegexPattern, RequireReturn, ScopeRef};

        let scope = || ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]);
        let pattern = || RegexPattern::new("^Result<").unwrap();
        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .require_returns(vec![RequireReturn::new(
                    "r".to_string(),
                    scope(),
                    pattern(),
                    "m".to_string(),
                    None,
                    Severity::Error,
                )])
                .deny_returns(vec![DenyReturn::new(
                    "d".to_string(),
                    scope(),
                    pattern(),
                    "m".to_string(),
                    None,
                    Severity::Error,
                )])
                .build()
                .unwrap(),
        );
        let rules = create_rules_shared(&config);
        let built: Vec<(&str, &str)> = rules.iter().map(|r| (r.code(), r.name())).collect();
        assert_eq!(
            built,
            [("ALD008", "require-return"), ("ALD012", "deny-return")]
        );
    }

    #[test]
    fn create_rules_shared_builds_the_deny_type_rule() {
        use crate::declarative::model::{
            DenyType, RegexPattern, ScopeRef, TypePosition, TypedNameMatcher,
        };

        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .deny_types(vec![DenyType::new(
                    "t".to_string(),
                    ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]),
                    TypedNameMatcher::new(
                        TypePosition::ALL.to_vec(),
                        RegexPattern::new("^id$").unwrap(),
                        RegexPattern::new("^String$").unwrap(),
                    )
                    .unwrap(),
                    "m".to_string(),
                    None,
                    Severity::Error,
                )])
                .build()
                .unwrap(),
        );
        let rules = create_rules_shared(&config);
        let built: Vec<(&str, &str)> = rules.iter().map(|r| (r.code(), r.name())).collect();
        assert_eq!(built, [("ALD013", "deny-type")]);
    }

    #[test]
    fn create_rules_shared_builds_the_deny_call_rule() {
        use crate::declarative::model::{CallName, DenyCall, ScopeRef};

        let deny_call = DenyCall::new(
            "c".to_string(),
            ScopeRef::Inline(vec![GlobPattern::new("src/**").unwrap()]),
            vec![CallName::new("println").unwrap()],
            vec![],
            "m".to_string(),
            None,
            Severity::Error,
        )
        .unwrap();
        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .deny_calls(vec![deny_call])
                .build()
                .unwrap(),
        );
        let rules = create_rules_shared(&config);
        let built: Vec<(&str, &str)> = rules.iter().map(|r| (r.code(), r.name())).collect();
        assert_eq!(built, [("ALD014", "deny-call")]);
    }

    #[test]
    fn create_project_rules_is_empty_without_acyclic() {
        let config = model::DeclarativeConfig::empty();
        assert!(create_project_rules(config).is_empty());
    }

    #[test]
    fn create_project_rules_shared_builds_the_acyclic_rule() {
        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .scopes(vec![Scope::new(
                    ScopeName::new("domain").unwrap(),
                    vec![GlobPattern::new("src/domain/**").unwrap()],
                )])
                .acyclics(vec![Acyclic::new(None, None, None, Severity::Error)])
                .build()
                .unwrap(),
        );
        let rules = create_project_rules_shared(&config);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name(), "acyclic");
        assert_eq!(rules[0].code(), "ALD009");
    }

    #[test]
    fn create_project_rules_shared_builds_the_independent_rule() {
        use crate::declarative::model::Independent;

        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .scopes(vec![
                    Scope::new(
                        ScopeName::new("billing").unwrap(),
                        vec![GlobPattern::new("src/billing/**").unwrap()],
                    ),
                    Scope::new(
                        ScopeName::new("shipping").unwrap(),
                        vec![GlobPattern::new("src/shipping/**").unwrap()],
                    ),
                ])
                .independents(vec![Independent::new(
                    None,
                    vec![
                        ScopeName::new("billing").unwrap(),
                        ScopeName::new("shipping").unwrap(),
                    ],
                    None,
                    Severity::Error,
                )
                .unwrap()])
                .build()
                .unwrap(),
        );
        let rules = create_project_rules_shared(&config);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name(), "independent");
        assert_eq!(rules[0].code(), "ALD010");
    }

    #[test]
    fn create_project_rules_shared_builds_the_allow_dep_rule() {
        use crate::declarative::model::AllowDep;

        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .scopes(vec![
                    Scope::new(
                        ScopeName::new("domain").unwrap(),
                        vec![GlobPattern::new("src/domain/**").unwrap()],
                    ),
                    Scope::new(
                        ScopeName::new("shared").unwrap(),
                        vec![GlobPattern::new("src/shared/**").unwrap()],
                    ),
                ])
                .allow_deps(vec![AllowDep::new(
                    None,
                    ScopeName::new("domain").unwrap(),
                    vec![ScopeName::new("shared").unwrap()],
                    None,
                    Severity::Error,
                )
                .unwrap()])
                .build()
                .unwrap(),
        );
        let rules = create_project_rules_shared(&config);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].name(), "allow-dep");
        assert_eq!(rules[0].code(), "ALD011");
    }

    #[test]
    fn create_project_rules_shared_builds_both_when_both_are_declared() {
        use crate::declarative::model::Independent;

        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .scopes(vec![
                    Scope::new(
                        ScopeName::new("billing").unwrap(),
                        vec![GlobPattern::new("src/billing/**").unwrap()],
                    ),
                    Scope::new(
                        ScopeName::new("shipping").unwrap(),
                        vec![GlobPattern::new("src/shipping/**").unwrap()],
                    ),
                ])
                .acyclics(vec![Acyclic::new(None, None, None, Severity::Error)])
                .independents(vec![Independent::new(
                    None,
                    vec![
                        ScopeName::new("billing").unwrap(),
                        ScopeName::new("shipping").unwrap(),
                    ],
                    None,
                    Severity::Error,
                )
                .unwrap()])
                .build()
                .unwrap(),
        );
        let rules = create_project_rules_shared(&config);
        assert_eq!(rules.len(), 2);
    }

    #[test]
    fn create_project_rules_shared_builds_all_three_when_all_are_declared() {
        use crate::declarative::model::{AllowDep, Independent};

        let config = Arc::new(
            model::DeclarativeConfig::builder()
                .scopes(vec![
                    Scope::new(
                        ScopeName::new("billing").unwrap(),
                        vec![GlobPattern::new("src/billing/**").unwrap()],
                    ),
                    Scope::new(
                        ScopeName::new("shipping").unwrap(),
                        vec![GlobPattern::new("src/shipping/**").unwrap()],
                    ),
                ])
                .acyclics(vec![Acyclic::new(None, None, None, Severity::Error)])
                .independents(vec![Independent::new(
                    None,
                    vec![
                        ScopeName::new("billing").unwrap(),
                        ScopeName::new("shipping").unwrap(),
                    ],
                    None,
                    Severity::Error,
                )
                .unwrap()])
                .allow_deps(vec![AllowDep::new(
                    None,
                    ScopeName::new("billing").unwrap(),
                    vec![ScopeName::new("shipping").unwrap()],
                    None,
                    Severity::Error,
                )
                .unwrap()])
                .build()
                .unwrap(),
        );
        let rules = create_project_rules_shared(&config);
        assert_eq!(rules.len(), 3);
    }
}
