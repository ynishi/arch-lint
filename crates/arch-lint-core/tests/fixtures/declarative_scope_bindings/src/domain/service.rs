use crate::infra;

pub fn connect() {
    infra::db::connect();
}
