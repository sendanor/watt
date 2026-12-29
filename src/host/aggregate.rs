//! One explicit byte grant for a fresh, synchronous Wasmtime store.
//! Unshared memories are charged at allocation, including host-created
//! bindings. Importing or exporting another handle never allocates again.
use wasmtime::{ResourceLimiter, Result, StoreLimits};

pub(crate) struct Aggregate {
    pub(super) host: StoreLimits,
    grant: Option<usize>,
    pub(super) used: usize,
    before_growth: Option<usize>,
}

impl Aggregate {
    // Install before any allocation. Drop the whole store on setup failure:
    // a failed initial allocation need not call memory_grow_failed.
    pub(super) fn new(host: StoreLimits, grant: Option<usize>) -> Self {
        Self {
            host,
            grant,
            used: 0,
            before_growth: None,
        }
    }
}

impl ResourceLimiter for Aggregate {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        // A store without a byte grant never reserves bytes or sets an undo
        // record. Delegate to the engine without writing that slot.
        let Some(grant) = self.grant else {
            return self.host.memory_growing(current, desired, maximum);
        };
        // Wasmtime reports a failed grow synchronously, before any next
        // request. No success callback exists. Keep only the latest undo.
        self.before_growth = None;
        if current > self.used || !self.host.memory_growing(current, desired, maximum)? {
            return Ok(false);
        }
        let Some(delta) = desired.checked_sub(current) else {
            return Ok(false);
        };
        let Some(next) = self.used.checked_add(delta) else {
            return Ok(false);
        };
        if next > grant {
            return Ok(false);
        }
        self.before_growth = Some(self.used);
        self.used = next;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> Result<()> {
        if self.grant.is_some() {
            self.used = self
                .before_growth
                .take()
                .ok_or_else(|| wasmtime::Error::msg("missing memory reservation"))?;
        }
        self.host.memory_grow_failed(error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        self.host.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> Result<()> {
        self.host.table_grow_failed(error)
    }

    fn instances(&self) -> usize {
        self.host.instances()
    }

    fn memories(&self) -> usize {
        self.host.memories()
    }

    fn tables(&self) -> usize {
        self.host.tables()
    }
}
