//! One explicit byte grant for a fresh, synchronous Wasmtime store.
//! Unshared memories are charged at allocation, including host-created
//! bindings. Importing or exporting another handle never allocates again.
use anyhow::{Context, Result};
use wasmtime::{Engine, ResourceLimiter, Store, StoreLimits};

pub(super) struct Aggregate {
    host: StoreLimits,
    grant: usize,
    used: usize,
    before_growth: Option<usize>,
}

impl Aggregate {
    // Install before any allocation. Drop the whole store on setup failure:
    // a failed initial allocation need not call memory_grow_failed.
    pub(super) fn store(engine: &Engine, host: StoreLimits, grant: usize) -> Store<Self> {
        let limits = Self {
            host,
            grant,
            used: 0,
            before_growth: None,
        };
        let mut store = Store::new(engine, limits);
        store.limiter(|limits| limits);
        store
    }

    pub(super) fn used(&self) -> usize {
        self.used
    }
}

impl ResourceLimiter for Aggregate {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        // Wasmtime 25 reports a failed grow synchronously, before any next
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
        if next > self.grant {
            return Ok(false);
        }
        self.before_growth = Some(self.used);
        self.used = next;
        Ok(true)
    }

    fn memory_grow_failed(&mut self, error: anyhow::Error) -> Result<()> {
        self.used = self
            .before_growth
            .take()
            .context("missing memory reservation")?;
        self.host.memory_grow_failed(error)
    }

    fn table_growing(&mut self, current: u32, desired: u32, maximum: Option<u32>) -> Result<bool> {
        self.host.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: anyhow::Error) -> Result<()> {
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
