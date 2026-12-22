'use strict';

const {moduleOf} = require('./lint-fixtures.cjs');

// The rule at equality comes from an independent, enumerated acceptance
// table. Do not compute expected values by calling the decision function.
const examples = [
    {now: 9, allowed: 1, remaining: 7},
    {now: 10, allowed: 0, remaining: 10},
    {now: 11, allowed: 0, remaining: 10},
];
const args = '(param $now i32) (param $expiry i32) (result i32)';
const compare = op => `(i32.${op}_u (local.get $now) (local.get $expiry))`;
const usePolicy = '  (import-source "permit.watt" "valid" (func $valid (param i32 i32) (result i32)))\n';
const decide = '(call $valid (local.get $now) (local.get $expiry))';

function permitProject(shared) {
    const client = (name, op) => moduleOf((shared ? usePolicy : '') +
        `  (func $${name} (export "${name}") ${args}
    (test (args 9 10) (expect 1))
    (test (args 11 10) (expect 0))
    ${shared ? decide : compare(op)})`);
    return {
        'checks.watt': `(interface $Status (func $step (param i32) (result i32)))
(test-suite $TickBoundary
  (target $Status)
  (test $step (args 9) (expect 1))
  (test $step (args 10) (expect 0))
  (test $step (args 11) (expect 0)))

;; @copyright 2026 Sendanor <info@sendanor.fi>
;; @license MIT
`,
        'ui.watt': client('show', 'le'),
        'command.watt': client('accept', 'lt'),
        ...(shared ? {'permit.watt': moduleOf(`  ;; The permit expires at the start of the named tick.
  (func $valid (export "valid") ${args}
    (test (args 10 10) (expect 0))
    ${compare('lt')})`)} : {}),
        'state.watt': moduleOf(`  (import-source "ui.watt" "show" (func $show (param i32 i32) (result i32)))
  (import-source "command.watt" "accept" (func $accept (param i32 i32) (result i32)))
  ;; This entry owns bytes [0, 8). Only accepted commands may debit credits.
  (memory (export "memory") 1)
  (record $Account (field $expiry i32) (field $credits i32))
  (func $step (export "step") (param $now i32) (result i32)
    (with-object $account $Account 0 8 (result i32)
      (record.set $Account $expiry (object.at $account 0) (i32.const 10))
      (record.set $Account $credits (object.at $account 0) (i32.const 10))
      (if (call $accept (local.get $now) (record.get $Account $expiry (object.at $account 0)))
        (then (record.set $Account $credits (object.at $account 0)
          (i32.sub (record.get $Account $credits (object.at $account 0)) (i32.const 3)))))
      (call $show (local.get $now) (record.get $Account $expiry (object.at $account 0)))))`),
    };
}

// A separate receipt rule can agree today and drift after a tariff change.
// The candidate rate belongs to the saved record, never to the live account.
function fareProject(shared, surcharge) {
    const rule = fee => `(i32.add (i32.mul (local.get $legs) (local.get $rate)) (i32.const ${fee}))`;
    const use = '  (import-source "fare.watt" "price" (func $price (param i32 i32) (result i32)))\n';
    const compute = shared ? '(call $price (local.get $legs) (local.get $rate))' : rule(surcharge);
    const check = shared ? compute : '(i32.add (i32.const 2) (i32.mul (local.get $rate) (local.get $legs)))';
    return {
        ...(shared ? {'fare.watt': moduleOf(`  ;; Calculate credits using only the supplied rate and leg count.
  (func $price (export "price") (param $legs i32) (param $rate i32) (result i32)
    ${rule(surcharge)})`)} : {}),
        'quote.watt': moduleOf((shared ? use : '') + `  (func $quote (export "quote") (param $legs i32) (param $rate i32) (result i32)
    ${compute})`),
        'restore.watt': moduleOf((shared ? use : '') + `  ;; Reject inconsistent receipts without touching the live rate.
  (global $live (export "live") (mut i32) (i32.const 90))
  (func $accept (export "accept") (param $legs i32) (param $rate i32) (param $receipt i32) (result i32)
    (i32.eq (local.get $receipt) ${check}))`),
    };
}

module.exports = {permitProject, examples, fareProject};
