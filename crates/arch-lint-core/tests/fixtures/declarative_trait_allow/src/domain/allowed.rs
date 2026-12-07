// Fixture: one allow on a trait covers the default method inside it, for the
// four rules that read imports and paths (ALD001-ALD004). Nothing here is
// reported.

#[arch_lint::allow(
    restrict_use,
    require_use,
    deny_scope_dep,
    layering,
    reason = "adapter trait, migrated in v2"
)]
pub trait Allowed {
    fn run(&self) {
        use log::info;

        let _ = sqlx::query("SELECT 1");
        crate::infra::db::connect();
        crate::handler::api::route();
    }
}
