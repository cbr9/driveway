use std::future::Future;
use std::time::Duration;

use tracing::warn;

use driveway_core::error::{CoreError, CoreResult};

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 5,
            base_delay: Duration::from_millis(250),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    pub fn fast_for_tests() -> Self {
        Self {
            max_retries: 4,
            base_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(50),
        }
    }

    pub fn delay_for(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        if let Some(ra) = retry_after {
            return ra.min(self.max_delay);
        }
        let exp = 1u64.checked_shl(attempt.min(16)).unwrap_or(u64::MAX);
        let raw = self.base_delay.saturating_mul(exp.min(u32::MAX as u64) as u32);
        raw.min(self.max_delay)
    }

    pub async fn run<F, Fut, T>(&self, mut op: F) -> CoreResult<T>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = CoreResult<T>>,
    {
        let mut attempt = 0u32;
        loop {
            match op().await {
                Ok(val) => return Ok(val),
                Err(err) if attempt < self.max_retries && is_retryable(&err) => {
                    let retry_after = match &err {
                        CoreError::RateLimited { retry_after, .. } => *retry_after,
                        _ => None,
                    };
                    let delay = self.delay_for(attempt, retry_after);
                    warn!(attempt, delay_ms = delay.as_millis() as u64, error = %err, "retrying request");
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }
}

pub fn is_retryable(err: &CoreError) -> bool {
    matches!(err, CoreError::RateLimited { .. } | CoreError::Offline(_))
}
