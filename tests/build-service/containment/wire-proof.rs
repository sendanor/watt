//! Standalone libtest target, built with the locked native unit dependencies.
//! No public CLI mode. Only the authenticated operator-side relay owns fd 0.
include!("../../../src/main.rs");

#[test]
#[ignore = "requires an authenticated private stream, sealed CLI and existing idle host ledger"]
fn reserved_wire_authorized_session() -> anyhow::Result<()> {
    build_jobs::server::broker_fixture::wire_fixture::run()
}
