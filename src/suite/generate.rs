//! Generation v1. Endpoints first, then the closest value to zero,
//! followed by a fixed SplitMix64 sequence over inclusive signed ranges.
use super::*;
use crate::source::{
    contract::{Evaluator, Expression, Property, Rule},
    expand::Located,
};

fn next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut bits = *state;
    bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d049bb133111eb);
    bits ^ (bits >> 31)
}

fn inputs(p: &Property, index: u64, state: &mut u64) -> Vec<i64> {
    p.ranges
        .iter()
        .map(|&(lo, hi)| {
            let (lo, hi) = (i64::from(lo), i64::from(hi));
            match index {
                0 => lo,
                1 => hi,
                2 => 0i64.clamp(lo, hi),
                _ => lo + (next(state) % (hi - lo + 1) as u64) as i64,
            }
        })
        .collect()
}

// TODO WATT-029 Generate contract cases in WATT in source order using the declared seeds, ranges and oracle.
pub fn apply(
    name: &str,
    ty: &FuncType,
    rule: &Rule,
    cases: &mut Vec<Case>,
    display: impl Fn(&Span) -> Span,
) -> Result<()> {
    rule.check_type(ty, &display)?;
    let mut pre = rule
        .contract
        .requires
        .as_ref()
        .map(Expression::evaluator)
        .transpose()?;
    for property in &rule.properties {
        generate_cases(name, ty, rule, property, &mut pre, cases).with_context(|| {
            Located(
                property.span.start,
                format!("{}: property {:?}", display(&property.span), property.name),
            )
        })?;
    }
    validate_with_location(name, rule, cases, display)
}

fn generate_cases(
    name: &str,
    ty: &FuncType,
    rule: &Rule,
    property: &Property,
    pre: &mut Option<Evaluator>,
    cases: &mut Vec<Case>,
) -> Result<()> {
    let mut oracle = property
        .oracle
        .as_ref()
        .map(Expression::evaluator)
        .transpose()?;
    ensure!(
        oracle.is_some() || rule.contract.ensures.is_some(),
        "missing independent oracle for {}",
        crate::output::single_line(&property.name)
    );
    let count = cases
        .len()
        .checked_add(property.cases as usize)
        .context("test case count exceeds this platform")?;
    super::check_count(count)?;
    let mut state = property.seed;
    // A host may grant the full u32 case range. Its attempt budget is wider.
    let budget = u64::from(property.cases) * 64 + 128;
    let mut attempts = 0;
    for index in 0..property.cases {
        let args = loop {
            ensure!(
                attempts < budget,
                "unsatisfiable constraints or generation budget exhausted"
            );
            let values = inputs(property, attempts, &mut state);
            attempts += 1;
            if let Some(check) = pre {
                if check.call(&values)? == 0 {
                    continue;
                }
            }
            break values;
        };
        let expect = match &mut oracle {
            Some(oracle) => oracle.call(&args)?,
            None => 0,
        };
        let inline = Inline {
            label: Some(format!("{}-{index}", property.name)),
            trap: None,
            function: 0,
            span: property.span.clone(),
            args: args.iter().map(i64::to_string).collect(),
            expect: expect.to_string(),
        };
        let mut case = Case::new(name, 0, ty, inline)?;
        case.generated = Some(Sample {
            property: property.name.clone(),
            seed: property.seed,
            index,
            version: 1,
        });
        if oracle.is_none() {
            case.expect = None;
            case.predicate = rule.contract.ensures.clone();
        }
        cases.push(case);
    }
    Ok(())
}

// Check the final set too. A precondition in an interface applies to inline
// examples and a precondition on the implementation applies to external cases.
pub fn validate(name: &str, rule: &Rule, cases: &[Case]) -> Result<()> {
    validate_with_location(name, rule, cases, Span::clone)
}

fn validate_with_location(
    name: &str,
    rule: &Rule,
    cases: &[Case],
    display: impl Fn(&Span) -> Span,
) -> Result<()> {
    let located = |case: &Case, message| {
        Located(
            case.span.start,
            format!(
                "{}: {message} for {}",
                display(&case.span),
                crate::output::single_line(&case.id)
            ),
        )
    };
    let mut pre = rule
        .contract
        .requires
        .as_ref()
        .map(Expression::evaluator)
        .transpose()?;
    let mut post = rule
        .contract
        .ensures
        .as_ref()
        .map(Expression::evaluator)
        .transpose()?;
    for case in cases.iter().filter(|case| case.target == name) {
        if let Some(check) = &mut pre {
            let result = check
                .call(&case.args)
                .with_context(|| located(case, "precondition evaluation failed"))?;
            ensure!(result != 0, located(case, "PRECONDITION_FAILED"));
        }
    }
    if let Some(check) = &mut post {
        for case in cases
            .iter()
            .filter(|c| c.target == name && c.predicate.is_none() && c.trap.is_none())
        {
            let mut values = case.args.clone();
            values.push(case.expect.context("missing expectation")?);
            let result = check
                .call(&values)
                .with_context(|| located(case, "postcondition evaluation failed"))?;
            ensure!(
                result != 0,
                located(case, "expectation contradicts postcondition")
            );
        }
    }
    Ok(())
}
