// Fixture: the control file. The same trait as `allowed.rs` without the
// attribute, so each of ALD001-ALD004 must still fire here: proof that the
// rules are active in this fixture at all.

pub trait Control {
    fn run(&self) {
        use log::info;

        let _ = sqlx::query("SELECT 1");
        crate::infra::db::connect();
        crate::handler::api::route();
    }
}
