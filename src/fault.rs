//! Errors that are shown to the user as an actionable status.

use std::{fmt, io, path::Path, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultKind {
    Missing,
    Ambiguous,
    Unsupported,
    Permission,
    Invalid,
    Unavailable,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    pub message: String,
}

impl Fault {
    pub fn new(kind: FaultKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn io(path: &Path, error: &io::Error) -> Self {
        let kind = match error.kind() {
            io::ErrorKind::NotFound => FaultKind::Missing,
            io::ErrorKind::PermissionDenied => FaultKind::Permission,
            _ => FaultKind::Unavailable,
        };
        Self::new(kind, format!("cannot access {}: {error}", path.display()))
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Fault {}

/// Exponential retry delay with an upper bound.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
    until: Option<Duration>,
}

impl Backoff {
    const FIRST: Duration = Duration::from_secs(2);
    const LIMIT: Duration = Duration::from_secs(60);

    pub fn fail(&mut self, now: Duration) {
        let delay = Self::FIRST
            .saturating_mul(1 << self.failures.min(5))
            .min(Self::LIMIT);
        self.failures += 1;
        self.until = Some(now + delay);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn ready(&self, now: Duration) -> bool {
        self.until.is_none_or(|until| now >= until)
    }

    pub fn until(&self) -> Option<Duration> {
        self.until
    }
}
