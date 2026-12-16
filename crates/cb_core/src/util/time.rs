#![allow(clippy::disallowed_methods, reason = "G2 时间唯一来源")]

use std::time::{SystemTime, UNIX_EPOCH};

pub trait Clock: Send + Sync {
	fn now_ms(&self) -> i64;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl SystemClock {
	pub fn new() -> Self {
		Self
	}
}

impl Clock for SystemClock {
	fn now_ms(&self) -> i64 {
		now_ms()
	}
}

/// Wall-clock milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
	match SystemTime::now().duration_since(UNIX_EPOCH) {
		Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
		Err(_) => 0,
	}
}
