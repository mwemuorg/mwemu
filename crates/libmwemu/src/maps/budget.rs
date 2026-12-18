use std::cell::Cell;
use std::error::Error;
use std::fmt;
use std::rc::Rc;

/// First guest backing allocation refused by the host's analysis policy, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestMemoryLimitExceeded {
    pub limit: u64,
    pub used: u64,
    pub requested: u64,
}

impl fmt::Display for GuestMemoryLimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "guest memory limit exceeded (limit={}, used={}, additional={})",
            self.limit, self.used, self.requested
        )
    }
}

impl Error for GuestMemoryLimitExceeded {}

#[derive(Default)]
struct Account {
    limit: Cell<Option<u64>>,
    used: Cell<u64>,
    stop: Cell<Option<GuestMemoryLimitExceeded>>,
}

#[derive(Clone, Default)]
pub(crate) struct MemoryBudget(Rc<Account>);

impl MemoryBudget {
    pub(super) fn independent(&self) -> Self {
        let budget = Self::default();
        budget.0.limit.set(self.0.limit.get());
        budget
    }

    pub(super) fn set_limit(&self, limit: Option<u64>) -> Result<(), GuestMemoryLimitExceeded> {
        if let Some(limit) = limit
            && self.used() > limit
        {
            return Err(GuestMemoryLimitExceeded {
                limit,
                used: self.used(),
                requested: 0,
            });
        }
        self.0.limit.set(limit);
        self.0.stop.set(None);
        Ok(())
    }

    pub(super) fn used(&self) -> u64 {
        self.0.used.get()
    }

    pub(super) fn limit(&self) -> Option<u64> {
        self.0.limit.get()
    }

    pub(super) fn stop(&self) -> Option<GuestMemoryLimitExceeded> {
        self.0.stop.get()
    }

    pub(crate) fn check_growth(&self, bytes: u64) -> Result<(), GuestMemoryLimitExceeded> {
        if let Some(stop) = self.stop() {
            return Err(stop);
        }
        if let Some(limit) = self.0.limit.get()
            && bytes > limit - self.used()
        {
            let stop = GuestMemoryLimitExceeded {
                limit,
                used: self.used(),
                requested: bytes,
            };
            self.0.stop.set(Some(stop));
            return Err(stop);
        }
        Ok(())
    }
}

/// Follows the lifetime of one private byte buffer or one shared store.
#[derive(Default)]
pub(super) struct BackingCharge {
    budget: Option<MemoryBudget>,
    bytes: Cell<u64>,
}

impl BackingCharge {
    pub(super) fn attach(&mut self, budget: &MemoryBudget, bytes: u64) {
        self.record(0);
        self.budget = Some(budget.clone());
        self.record(bytes);
    }

    pub(super) fn check_size(&self, size: u64) -> Result<(), GuestMemoryLimitExceeded> {
        if let Some(budget) = &self.budget {
            budget.check_growth(size.saturating_sub(self.bytes.get()))?;
        }
        Ok(())
    }

    pub(super) fn record(&self, size: u64) {
        if let Some(budget) = &self.budget {
            let old = self.bytes.replace(size);
            budget.0.used.set(budget.used() - old + size);
        }
    }
}

// Host snapshots are independent. Maps attaches each copied buffer to the
// destination account after admitting a guest fork.
impl Clone for BackingCharge {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Drop for BackingCharge {
    fn drop(&mut self) {
        self.record(0);
    }
}
