use crate::infra::db;

// The `use` line above reaches the scope and is the one report; the name used
// here adds none.
pub fn connect() {
    db::connect();
}
