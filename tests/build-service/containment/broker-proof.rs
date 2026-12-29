//! Compile only as an explicit standalone libtest target with the same
//! locked artifacts as the native unit binary. No Cargo test auto-discovery.
include!("../../../src/main.rs");

#[test]
#[ignore = "requires explicit owner approval, explicit storage grant and a reserved Linux host"]
fn supervised_build_restart_on_verified_volume() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::run()
}

#[test]
#[ignore = "only the authorized broker restart test may invoke the live producer"]
fn supervised_build_producer_on_verified_volume() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::produce()
}

#[test]
#[ignore = "provisions a fresh ledger for the explicitly authorized standalone proof"]
fn supervised_build_provision_new_ledger() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::provision()
}
