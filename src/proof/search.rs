//! Optional, untrusted proof search. Verification never invokes this module.
use super::{
    kernel::{Claim, Step},
    Evidence, Replay,
};
use anyhow::Result;

pub fn propose(claim: &Claim<'_>, replay: &Replay<'_>) -> Result<Evidence> {
    let mut steps = Vec::new();
    let proof = claim.interpret(&mut |at, op, left, right| {
        let (rule, operand) = match (op, left, right) {
            ("add", x, "0") => ("add-zero-right", x),
            ("add", "0", x) => ("add-zero-left", x),
            ("sub", x, "0") => ("sub-zero-right", x),
            ("mul", x, "1") => ("mul-one-right", x),
            _ => return Ok(None),
        };
        steps.push(Step {
            at,
            rule: rule.into(),
            operand: operand.into(),
        });
        Ok(Some(operand.into()))
    });
    let Err(reason) = proof else {
        return Ok(Evidence::Proof { steps });
    };
    // A failed search is never a proof of failure. Each proposed witness
    // has to satisfy the precondition and fail on the actual module.
    for value in [0, 1, -1, i32::MIN, i32::MAX] {
        let inputs = vec![value; replay.rule.arity];
        if replay.check(&inputs)?.is_some() {
            return Ok(Evidence::Counterexample { inputs });
        }
    }
    Err(reason)
}
