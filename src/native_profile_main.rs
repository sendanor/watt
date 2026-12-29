// The dedicated optional operator entrypoint shares the exact trusted host,
// budgets and validators. Cargo applies the same unsafe-code prohibition to
// both binary targets; only this binary's compile-time identity may grant it.
include!("main.rs");
