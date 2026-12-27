//! Fixed-window rate limits kept in memory per process, as express-rate-limit
//! did. A successful sign-in gives back what it counted, so only failures add up.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::response::{IntoResponse, Response};
use dashmap::DashMap;

use crate::error::ApiError;

#[derive(Clone, Copy)]
pub struct LimitSpec {
    pub window: Duration,
    pub max: u32,
    pub message: &'static str,
}

const MIN: Duration = Duration::from_secs(60);

pub const AUTH: LimitSpec =
    LimitSpec { window: Duration::from_secs(900), max: 25, message: "Too many requests, please try again later" };
/// Every new account costs a password hash and may name any address.
pub const SIGNUPS_PER_IP: LimitSpec = LimitSpec {
    window: Duration::from_secs(3600),
    max: 30,
    message: "Too many sign-ups from this network, please try again later",
};
pub const LOGIN_FAILURES_PER_IP: LimitSpec = LimitSpec {
    window: Duration::from_secs(900),
    max: 100,
    message: "Too many failed sign-in attempts from this network, please try again later",
};
pub const LOGIN_FAILURES_PER_ACCOUNT: LimitSpec = LimitSpec {
    window: Duration::from_secs(900),
    max: 20,
    message: "Too many failed sign-in attempts for this account, please try again later",
};
pub const MFA: LimitSpec =
    LimitSpec { window: MIN, max: 5, message: "Too many MFA verification attempts, please try again in a minute" };
pub const BACKUP_CODES: LimitSpec = LimitSpec {
    window: Duration::from_secs(600),
    max: 3,
    message: "Too many backup code regeneration attempts, please try again later",
};
pub const STORAGE_CONFIG: LimitSpec = LimitSpec {
    window: Duration::from_secs(900),
    max: 20,
    message: "Too many storage connection attempts, please try again later",
};
pub const API: LimitSpec =
    LimitSpec { window: Duration::from_secs(900), max: 10_000, message: "Too many requests, please try again later" };
/// A signed-in user's budget: a desktop app keeping a large drive in sync, or
/// copying a folder of thousands of files into it, legitimately makes many requests.
pub const API_USER: LimitSpec =
    LimitSpec { window: Duration::from_secs(900), max: 30_000, message: "Too many requests, please try again later" };
pub const UPLOAD: LimitSpec =
    LimitSpec { window: Duration::from_secs(1800), max: 20_000, message: "Too many uploads, please try again later" };

#[derive(Clone, Default)]
pub struct RateLimits {
    windows: Arc<DashMap<String, (Instant, u32)>>,
    sse: Arc<DashMap<String, u32>>,
}

/// A refused request: 429 with RateLimit headers.
pub struct Limited {
    spec: LimitSpec,
    reset: Duration,
}

impl From<Limited> for ApiError {
    fn from(l: Limited) -> Self {
        let secs = l.reset.as_secs().max(1);
        Self::too_many(l.spec.message)
            .with("error", l.spec.message)
            .header("ratelimit-limit", l.spec.max)
            .header("ratelimit-remaining", 0)
            .header("ratelimit-reset", secs)
            .header("retry-after", secs)
    }
}

impl IntoResponse for Limited {
    fn into_response(self) -> Response {
        ApiError::from(self).into_response()
    }
}

impl RateLimits {
    fn bucket(&self, spec: &LimitSpec, key: &str) -> String {
        format!("{}:{}:{key}", spec.window.as_secs(), spec.max)
    }

    /// Refuse when the key has used up its window; otherwise count this request.
    /// Returns when that window began, which `refund` asks for.
    pub fn check(&self, spec: LimitSpec, key: &str) -> Result<Instant, Limited> {
        let now = Instant::now();
        let mut entry = self.windows.entry(self.bucket(&spec, key)).or_insert((now, 0));
        if now.duration_since(entry.0) >= spec.window {
            *entry = (now, 0);
        }
        if entry.1 >= spec.max {
            return Err(Limited { spec, reset: spec.window.saturating_sub(now.duration_since(entry.0)) });
        }
        entry.1 += 1;
        Ok(entry.0)
    }

    /// Give back what `check` counted. Counting first keeps requests sent at once from
    /// all passing before the first of them has failed. A window that is over counts nothing
    /// any more, and the next one never counted this request.
    pub fn refund(&self, spec: LimitSpec, key: &str, window: Instant) {
        if let Some(mut entry) = self.windows.get_mut(&self.bucket(&spec, key)).filter(|entry| entry.0 == window) {
            entry.1 = entry.1.saturating_sub(1);
        }
    }

    /// Hold an SSE slot for a user; `None` when they already have too many streams open.
    pub fn acquire_sse(&self, user_id: &str, max: u32) -> Option<SseSlot> {
        let mut count = self.sse.entry(user_id.to_string()).or_insert(0);
        if *count >= max {
            return None;
        }
        *count += 1;
        Some(SseSlot { limits: self.clone(), user_id: user_id.to_string() })
    }

    /// Drop expired windows; run periodically.
    pub fn prune(&self) {
        let now = Instant::now();
        self.windows.retain(|key, (start, _)| {
            let secs: u64 = key.split(':').next().and_then(|s| s.parse().ok()).unwrap_or(3600);
            now.duration_since(*start) < Duration::from_secs(secs)
        });
    }
}

/// Released when the SSE stream ends.
pub struct SseSlot {
    limits: RateLimits,
    user_id: String,
}

impl Drop for SseSlot {
    fn drop(&mut self) {
        if let Some(mut count) = self.limits.sse.get_mut(&self.user_id) {
            *count = count.saturating_sub(1);
        }
        self.limits.sse.remove_if(&self.user_id, |_, c| *c == 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_and_refunds() {
        let limits = RateLimits::default();
        let spec = LimitSpec { window: Duration::from_secs(60), max: 2, message: "x" };
        assert!(limits.check(spec, "k").is_ok());
        let window = limits.check(spec, "k").ok().expect("one more");
        assert!(limits.check(spec, "k").is_err());
        limits.refund(spec, "k", window);
        assert!(limits.check(spec, "k").is_ok());
        assert!(limits.check(spec, "k").is_err());
        limits.refund(spec, "k", window - Duration::from_millis(1));
        assert!(limits.check(spec, "k").is_err(), "counted in an earlier window");
        let slot = limits.acquire_sse("u", 1);
        assert!(slot.is_some());
        assert!(limits.acquire_sse("u", 1).is_none());
        drop(slot);
        assert!(limits.acquire_sse("u", 1).is_some());
    }
}
