//! Check a proof by replaying the target, never a program supplied as evidence.
//! Terms have an injective prefix spelling, with no user-controlled identifiers.
use super::model::{Op, Program};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub at: usize,
    pub rule: String,
    pub operand: String,
}

pub struct Claim<'a> {
    pub program: &'a Program,
    pub index: u32,
    pub pre: Option<Program>,
    pub post: Option<Program>,
}

impl Claim<'_> {
    // The generator and checker share only the symbolic interpreter. The
    // checker supplies a separate rule validator instead of a search policy.
    pub fn interpret(&self, rewrite: &mut Rewrite<'_>) -> Result<()> {
        let n = self.program.functions[self.index as usize].arity;
        let mut args = (0..n).map(|i| format!("arg{i}")).collect::<Vec<_>>();
        let mut machine = Machine {
            rewrite,
            steps: 0,
            condition: "1".into(),
        };
        if let Some(pre) = &self.pre {
            machine.condition = machine.eval(pre, 0, args.clone(), 0)?;
        }
        let result = machine.eval(self.program, self.index, args.clone(), 0)?;
        if let Some(post) = &self.post {
            args.push(result);
            let conclusion = machine.eval(post, 0, args, 0)?;
            ensure!(machine.holds(&conclusion), "postcondition remains open");
        }
        Ok(())
    }

    pub fn check(&self, steps: &[Step]) -> Result<()> {
        let mut remaining = steps.iter().peekable();
        self.interpret(&mut |at, op, left, right| {
            let Some(step) = remaining.next_if(|step| step.at == at) else {
                return Ok(None);
            };
            let operand = step.operand.as_str();
            let valid = match step.rule.as_str() {
                "add-zero-right" => op == "add" && left == operand && right == "0",
                "add-zero-left" => op == "add" && left == "0" && right == operand,
                "sub-zero-right" => op == "sub" && left == operand && right == "0",
                "mul-one-right" => op == "mul" && left == operand && right == "1",
                _ => false,
            };
            ensure!(valid, "invalid rule or operand at instruction {at}");
            Ok(Some(operand.to_owned()))
        })?;
        ensure!(remaining.next().is_none(), "unused or unordered proof step");
        Ok(())
    }
}

type Rewrite<'a> = dyn FnMut(usize, &str, &str, &str) -> Result<Option<String>> + 'a;

struct Machine<'a> {
    rewrite: &'a mut Rewrite<'a>,
    steps: usize,
    condition: String,
}

impl Machine<'_> {
    fn holds(&self, term: &str) -> bool {
        term == "1" || term == self.condition
    }

    fn eval(
        &mut self,
        program: &Program,
        index: u32,
        mut locals: Vec<String>,
        depth: usize,
    ) -> Result<String> {
        ensure!(depth < 16, "call depth budget exceeded");
        let function = &program.functions[index as usize];
        ensure!(locals.len() == function.arity, "signature mismatch");
        locals.resize(function.arity + function.locals, "0".into());
        let mut stack = Vec::<String>::new();
        // Validation guarantees all local and function indices, operand counts
        // and one final stack value. The decoder rejects general control flow.
        for op in &function.code {
            self.steps += 1;
            ensure!(self.steps <= 1024, "symbolic work budget exceeded");
            let term = match op {
                Op::Get(i) => locals[*i as usize].clone(),
                Op::Tee(i) => {
                    locals[*i as usize] = stack.last().context("missing local value")?.clone();
                    continue;
                }
                Op::Const(value) => value.to_string(),
                Op::Eqz => format!("eqz({})", stack.pop().context("missing condition")?),
                Op::Guard => {
                    let condition = stack.pop().context("missing assertion")?;
                    ensure!(
                        condition == "0"
                            || condition == "eqz(1)"
                            || condition == format!("eqz({})", self.condition),
                        "possible assertion trap"
                    );
                    continue;
                }
                Op::Call(i) => {
                    let n = program.functions[*i as usize].arity;
                    let args = stack.split_off(stack.len() - n);
                    self.eval(program, *i, args, depth + 1)?
                }
                Op::Binary(op) => {
                    let right = stack.pop().context("missing right operand")?;
                    let left = stack.pop().context("missing left operand")?;
                    if let Some(term) = (self.rewrite)(self.steps, op, &left, &right)? {
                        term
                    } else if *op == "eq" && left == right {
                        "1".into()
                    } else {
                        format!("{op}({left},{right})")
                    }
                }
            };
            ensure!(term.len() <= 1024, "symbolic term budget exceeded");
            stack.push(term);
        }
        stack.pop().context("missing return value")
    }
}
