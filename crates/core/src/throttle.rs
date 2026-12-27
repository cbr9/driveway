use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

/// Async token-bucket bandwidth limiter (`0` bytes/sec = unlimited).
#[derive(Debug, Clone)]
pub struct BandwidthLimiter {
    bytes_per_sec: Arc<AtomicU64>,
    state: Arc<Mutex<BucketState>>,
}

impl BandwidthLimiter {
    pub fn new(bytes_per_sec: u64) -> Self {
        Self {
            bytes_per_sec: Arc::new(AtomicU64::new(bytes_per_sec)),
            state: Arc::new(Mutex::new(BucketState {
                tokens: bytes_per_sec as f64,
                last_refill: Instant::now(),
            })),
        }
    }

    pub fn unlimited() -> Self {
        Self::new(0)
    }

    pub fn set_limit_kbps(&self, kbps: u64) {
        let bps = kbps.saturating_mul(1024);
        self.bytes_per_sec.store(bps, Ordering::Relaxed);
    }

    pub fn limit_kbps(&self) -> u64 {
        self.bytes_per_sec.load(Ordering::Relaxed) / 1024
    }

    pub fn limit_bytes_per_sec(&self) -> u64 {
        self.bytes_per_sec.load(Ordering::Relaxed)
    }

    pub async fn acquire(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        loop {
            let rate = self.bytes_per_sec.load(Ordering::Relaxed);
            if rate == 0 {
                return;
            }
            let rate_f = rate as f64;
            let need = bytes as f64;
            let wait = {
                let mut st = self.state.lock().await;
                let now = Instant::now();
                let elapsed = now.duration_since(st.last_refill).as_secs_f64();
                st.last_refill = now;
                // Allow a 1-second burst capped at rate.
                st.tokens = (st.tokens + elapsed * rate_f).min(rate_f.max(need));
                if st.tokens >= need {
                    st.tokens -= need;
                    None
                } else {
                    let deficit = need - st.tokens;
                    st.tokens = 0.0;
                    Some(Duration::from_secs_f64((deficit / rate_f).min(30.0)))
                }
            };
            match wait {
                None => return,
                Some(d) => tokio::time::sleep(d).await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unlimited_returns_immediately_and_rate_limit_delays() {
        let lim = BandwidthLimiter::unlimited();
        assert_eq!(lim.limit_kbps(), 0);
        let t0 = Instant::now();
        lim.acquire(10 * 1024 * 1024).await;
        assert!(t0.elapsed() < Duration::from_millis(50));

        // 10 KiB/s -> bursting 10 KiB uses the bucket, next 2 KiB waits ~200ms.
        lim.set_limit_kbps(10);
        assert_eq!(lim.limit_kbps(), 10);
        lim.acquire(10 * 1024).await;
        let t1 = Instant::now();
        lim.acquire(2 * 1024).await;
        assert!(t1.elapsed() >= Duration::from_millis(120));
    }
}
