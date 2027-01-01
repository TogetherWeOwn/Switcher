//! Linux load, power management and scheduled reset notifications.

mod alerts;
mod awake;
mod fleet;
mod metrics;

pub use alerts::*;
pub use awake::*;
pub use fleet::*;
pub use metrics::*;

use std::time::{SystemTime, UNIX_EPOCH};
use switcher_domain::Timestamp;

pub trait Clock {
    fn now(&self) -> Timestamp;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_secs().min(i64::MAX as u64) as i64,
            Err(error) => -(error.duration().as_secs().min(i64::MAX as u64) as i64),
        };
        Timestamp(now)
    }
}
