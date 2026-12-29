//! Use the ordinary reserved worker policy and live host observations.
//! Only the standalone proof calls this helper. The caller owns a private
//! connected socket on stdin, the SSH transport and an overall deadline.
use super::super::*;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

pub fn run() -> Result<()> {
    ensure!(std::env::var("WATT_WIRE_PROOF")? == "1", "missing approval");
    let base = std::env::current_dir()?;
    let profiles = base.join("profiles");
    let scratch = base.join("work");
    let bytes = private_config_bytes(&base.join("admission.json"))?;
    let mut json = serde_json::Deserializer::from_slice(&bytes);
    let admission: Admission = object(&mut json)?;
    json.end()?;
    let (mut policy, budget) = admission.policy(&profiles)?;
    let host = &admission.host;
    if let Some(unit) = &host.service_unit {
        ensure!(unit.storage == StorageMode::Quota, "expected direct worker");
        policy = policy.service_unit(unit.capture(
            host,
            &admission.worker,
            &scratch,
            &profiles,
            &budget,
        )?)?;
    }
    let policy = policy.enforce()?;
    let socket = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let timeout = Duration::from_secs(std::env::var("WATT_WIRE_SECONDS")?.parse()?);
    socket.set_read_timeout(Some(timeout))?;
    socket.set_write_timeout(Some(timeout))?;
    let mut input = BufReader::new(&socket);
    let mut output = io::BufWriter::new(&socket);
    // Each bad first frame ends its own protocol session. A new greeting
    // follows only after complete teardown, with no attempt at resync.
    let mut serve = || {
        crate::build_jobs::wire::serve_reserved(&base, &mut input, &mut output, &policy, || {
            host.available(&budget, &scratch)
        })
    };
    for _ in 0..2 {
        let rejection = serve().err().context("unexpected session success")?;
        ensure!(
            rejection.to_string() == "worker binding mismatch",
            "expected rejection of invalid first frame"
        );
    }
    serve()
}
