//! The clocks of the service.
//!
//! The standard library has no clock on `wasm32-unknown-unknown`, so the Worker
//! build reads the time from the runtime. The native build keeps the standard
//! types.

#[cfg(not(target_arch = "wasm32"))]
pub use std::time::Instant;

/// A moment for measuring durations, in milliseconds since the UNIX epoch.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(std::time::Duration);

#[cfg(target_arch = "wasm32")]
impl Instant {
    pub fn now() -> Self {
        Self(since_epoch())
    }

    pub fn elapsed(&self) -> std::time::Duration {
        Self::now().duration_since(*self)
    }

    pub fn checked_add(&self, duration: std::time::Duration) -> Option<Self> {
        self.0.checked_add(duration).map(Self)
    }

    /// The time since `earlier`, or zero when the clock went back.
    pub fn duration_since(&self, earlier: Self) -> std::time::Duration {
        self.0.saturating_sub(earlier.0)
    }
}

#[cfg(target_arch = "wasm32")]
impl std::ops::Add<std::time::Duration> for Instant {
    type Output = Self;
    fn add(self, duration: std::time::Duration) -> Self {
        Self(self.0 + duration)
    }
}

#[cfg(target_arch = "wasm32")]
impl std::ops::Sub<std::time::Duration> for Instant {
    type Output = Self;
    fn sub(self, duration: std::time::Duration) -> Self {
        Self(self.0.saturating_sub(duration))
    }
}

#[cfg(target_arch = "wasm32")]
fn since_epoch() -> std::time::Duration {
    std::time::Duration::from_millis(worker::Date::now().as_millis())
}

/// The current UTC time.
pub fn system_now() -> std::time::SystemTime {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
    }
    #[cfg(target_arch = "wasm32")]
    {
        std::time::UNIX_EPOCH + since_epoch()
    }
}

/// The current UTC time in whole seconds.
pub fn unix_seconds() -> i64 {
    system_now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}
