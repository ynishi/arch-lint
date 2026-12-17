//! Pure domain model for declarative architecture rules.
//!
//! This module contains no serde, no syn, no I/O dependencies.
//! All invariants are enforced at construction time via validated newtypes.
//!
//! # Layout
//!
//! - Validated newtypes shared by every rule kind ([`ScopeName`],
//!   [`GlobPattern`], [`UsePattern`], [`RegexPattern`], [`AttrPattern`],
//!   [`CallName`]) and the item selectors ([`ItemKind`], [`VisibilityFilter`],
//!   [`FnSelector`], [`TypePosition`], [`TypedNameMatcher`], [`CallKind`]).
//! - [`Scope`] / [`ScopeRef`] — named file scopes and references to them.
//! - One entity per rule kind: [`RestrictUse`] (ALD001), [`RequireUse`]
//!   (ALD002), [`ScopeDep`] (ALD003), [`Layering`] (ALD004), [`DenyAttr`]
//!   (ALD005), [`RequireAttr`] (ALD006), [`Naming`] (ALD007),
//!   [`RequireReturn`] (ALD008), [`Acyclic`] (ALD009), [`Independent`]
//!   (ALD010), [`AllowDep`] (ALD011), [`DenyReturn`] (ALD012),
//!   [`DenyType`] (ALD013) and [`DenyCall`] (ALD014).
//! - [`DeclarativeConfig`] / [`DeclarativeConfigBuilder`] — the aggregate
//!   root, which validates cross-references between rules and scopes.
//!
//! Rule entities keep their fields private; the aggregate root and the rule
//! implementations read them through the entities' accessors.

mod acyclic;
mod allow_dep;
mod attr;
mod config;
mod deny_call;
mod deny_return;
mod deny_type;
mod independent;
mod item;
mod layering;
mod naming;
mod require_return;
mod require_use;
mod restrict_use;
mod scope;
mod scope_dep;
mod vocab;

pub use acyclic::Acyclic;
pub use allow_dep::AllowDep;
pub use attr::{DenyAttr, RequireAttr};
pub use config::{DeclarativeConfig, DeclarativeConfigBuilder};
pub use deny_call::{CallKind, DenyCall};
pub use deny_return::DenyReturn;
pub use deny_type::{DenyType, TypePosition, TypedNameMatcher};
pub use independent::Independent;
pub use item::{FnSelector, ItemKind, VisibilityFilter};
pub use layering::Layering;
pub use naming::Naming;
pub use require_return::RequireReturn;
pub use require_use::RequireUse;
pub use restrict_use::RestrictUse;
pub use scope::{Scope, ScopeRef};
pub use scope_dep::ScopeDep;
pub use vocab::{AttrPattern, CallName, GlobPattern, RegexPattern, ScopeName, UsePattern};

/// Errors in domain model construction.
#[derive(Debug, Clone, thiserror::Error)]
#[non_exhaustive]
pub enum ModelError {
    /// Scope name is empty.
    #[error("scope name must not be empty")]
    EmptyScopeName,

    /// Scope name contains invalid characters.
    #[error("invalid scope name `{name}`: must be [a-z0-9-]")]
    InvalidScopeName {
        /// The invalid name.
        name: String,
    },

    /// Glob pattern is empty.
    #[error("glob pattern must not be empty")]
    EmptyGlobPattern,

    /// Glob pattern has invalid syntax.
    #[error("invalid glob pattern `{pattern}`: {reason}")]
    InvalidGlobPattern {
        /// The invalid pattern.
        pattern: String,
        /// Why it's invalid.
        reason: String,
    },

    /// Use pattern is empty.
    #[error("use pattern must not be empty")]
    EmptyUsePattern,

    /// A scope reference points to an undefined scope.
    #[error("{context}: unknown scope `{name}`")]
    UnknownScope {
        /// Where the reference was found.
        context: String,
        /// The undefined scope name.
        name: ScopeName,
    },

    /// Regex pattern is empty.
    #[error("regex pattern must not be empty")]
    EmptyRegexPattern,

    /// Regex pattern does not compile.
    #[error("invalid regex `{pattern}`: {reason}")]
    InvalidRegexPattern {
        /// The invalid pattern.
        pattern: String,
        /// Why it's invalid.
        reason: String,
    },

    /// Attribute pattern is empty.
    #[error("attribute pattern must not be empty")]
    EmptyAttrPattern,

    /// Attribute pattern is malformed.
    #[error("invalid attribute pattern `{pattern}`: {reason}")]
    InvalidAttrPattern {
        /// The invalid pattern.
        pattern: String,
        /// Why it's invalid.
        reason: String,
    },

    /// An item kind is not one of the supported values.
    #[error("unknown item kind `{value}`, expected: {allowed}")]
    InvalidItemKind {
        /// The invalid value.
        value: String,
        /// The accepted values, comma separated.
        allowed: String,
    },

    /// A visibility filter is neither `pub` nor `any`.
    #[error("unknown visibility `{value}`, expected: pub, any")]
    InvalidVisibility {
        /// The invalid value.
        value: String,
    },

    /// A type position is not one of the supported values.
    #[error("unknown type position `{value}`, expected: {allowed}")]
    InvalidTypePosition {
        /// The invalid value.
        value: String,
        /// The accepted values, comma separated.
        allowed: String,
    },

    /// A `[[deny-type]]` block lists no position to check.
    #[error("deny-type `on` must list at least one position")]
    EmptyTypePositions,

    /// A macro or method name is not one identifier.
    #[error(
        "invalid call name `{value}`: expected one identifier, without `!`, `::`, `#` or spaces"
    )]
    InvalidCallName {
        /// The invalid name.
        value: String,
    },

    /// A `[[deny-call]]` block lists neither a macro nor a method.
    #[error("deny-call needs at least one name in `macros` or `methods`")]
    EmptyDenyCall,

    /// A layering has fewer than two layers.
    #[error("layering `order` needs at least 2 scopes, got {count}")]
    LayerOrderTooShort {
        /// How many layers were given.
        count: usize,
    },

    /// A layering repeats the same scope.
    #[error("layering `order` lists scope `{name}` more than once")]
    DuplicateLayer {
        /// The repeated scope name.
        name: ScopeName,
    },

    /// An `[[independent]]` block has fewer than two scopes.
    #[error("independent `scopes` needs at least 2 entries, got {count}")]
    IndependentTooFewScopes {
        /// How many scopes were given.
        count: usize,
    },

    /// An `[[independent]]` block repeats the same scope.
    #[error("independent `scopes` lists scope `{name}` more than once")]
    DuplicateIndependentScope {
        /// The repeated scope name.
        name: ScopeName,
    },

    /// An `[[allow-dep]]` block's `to` list contains its own `from` scope.
    #[error("allow-dep `to` must not contain its own `from` scope `{name}`")]
    AllowDepToContainsFrom {
        /// The scope that is both `from` and listed in `to`.
        name: ScopeName,
    },

    /// An `[[allow-dep]]` block's `to` list repeats the same scope.
    #[error("allow-dep `to` lists scope `{name}` more than once")]
    DuplicateAllowDepTarget {
        /// The repeated scope name.
        name: ScopeName,
    },
}

/// Fixtures shared by the tests of more than one submodule.
#[cfg(test)]
pub(super) mod test_support {
    use super::{Layering, ScopeName};
    use crate::types::Severity;

    /// A three-layer `handler → domain → infra` layering named `clean-arch`.
    pub(crate) fn make_layering(adjacent_only: bool) -> Layering {
        Layering::new(
            Some("clean-arch".to_string()),
            vec![
                ScopeName::new("handler").unwrap(),
                ScopeName::new("domain").unwrap(),
                ScopeName::new("infra").unwrap(),
            ],
            "Layers may only depend downward.".to_string(),
            None,
            Severity::Error,
        )
        .unwrap()
        .with_adjacent_only(adjacent_only)
    }
}
