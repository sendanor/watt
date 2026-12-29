//! Compile only as an explicit standalone libtest target with the same
//! locked artifacts as the native unit binary. No Cargo test auto-discovery.
include!("../../../src/main.rs");

#[test]
#[ignore = "requires explicit owner approval, private quota and a reserved Linux host"]
fn supervised_build_restart_on_verified_volume() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::run()
}

#[test]
#[ignore = "only the authorized broker restart test may invoke the live producer"]
fn supervised_build_producer_on_verified_volume() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::produce()
}
