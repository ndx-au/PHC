//! Lock-free counters rendered in Prometheus text format.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const BUCKETS_MS: [u64; 10] = [5, 10, 25, 50, 100, 250, 500, 1000, 2500, 10000];

pub struct Metrics {
    started: Instant,
    status: [AtomicU64; 6],
    pub php_executions: AtomicU64,
    pub php_failures: AtomicU64,
    pub php_panics: AtomicU64,
    pub rejected_busy: AtomicU64,
    pub rejected_rate: AtomicU64,
    pub in_flight: AtomicU64,
    #[cfg(feature = "ndx-ingress")]
    pub ingress_rejections: AtomicU64,
    #[cfg(feature = "ndx-ingress")]
    pub ingress_admission_ns: AtomicU64,
    #[cfg(feature = "ndx-ingress")]
    pub ingress_disconnects: AtomicU64,
    pub cancelled: AtomicU64,
    stages_us: [AtomicU64; 4],
    stages_count: [AtomicU64; 4],
    timeouts: AtomicU64,
    duration_buckets: [AtomicU64; BUCKETS_MS.len()],
    duration_sum_us: AtomicU64,
    duration_count: AtomicU64,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            status: Default::default(),
            php_executions: AtomicU64::new(0),
            php_failures: AtomicU64::new(0),
            php_panics: AtomicU64::new(0),
            rejected_busy: AtomicU64::new(0),
            rejected_rate: AtomicU64::new(0),
            in_flight: AtomicU64::new(0),
            #[cfg(feature = "ndx-ingress")]
            ingress_rejections: AtomicU64::new(0),
            #[cfg(feature = "ndx-ingress")]
            ingress_admission_ns: AtomicU64::new(0),
            #[cfg(feature = "ndx-ingress")]
            ingress_disconnects: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            stages_us: Default::default(),
            stages_count: Default::default(),
            timeouts: AtomicU64::new(0),
            duration_buckets: Default::default(),
            duration_sum_us: AtomicU64::new(0),
            duration_count: AtomicU64::new(0),
        }
    }
}

pub struct Snapshot {
    pub cached_scripts: usize,
    pub retained_bytes: u64,
    pub pool_size: usize,
    pub pool_busy: usize,
    pub pool_queued: usize,
    pub pg_idle: usize,
}

pub(crate) struct StageTimer<'a> {
    metrics: &'a Metrics,
    stage: usize,
    started: Instant,
}
impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        self.metrics.observe_stage(self.stage, self.started);
    }
}

impl Metrics {
    pub(crate) fn timer(&self, stage: usize) -> StageTimer<'_> {
        StageTimer {
            metrics: self,
            stage,
            started: Instant::now(),
        }
    }

    pub fn observe_stage(&self, stage: usize, started: Instant) {
        self.record_us(stage, started.elapsed().as_micros() as u64);
    }

    pub(crate) fn record_us(&self, stage: usize, us: u64) {
        self.stages_us[stage].fetch_add(us, Ordering::Relaxed);
        self.stages_count[stage].fetch_add(1, Ordering::Relaxed);
    }

    pub fn observe(&self, status: u16, started: Instant) {
        if matches!(status, 408 | 504) {
            self.timeouts.fetch_add(1, Ordering::Relaxed);
        }
        let class = (status / 100).clamp(1, 5) as usize;
        self.status[class].fetch_add(1, Ordering::Relaxed);
        let us = started.elapsed().as_micros() as u64;
        self.duration_sum_us.fetch_add(us, Ordering::Relaxed);
        self.duration_count.fetch_add(1, Ordering::Relaxed);
        for (i, b) in BUCKETS_MS.iter().enumerate() {
            if us <= b * 1000 {
                self.duration_buckets[i].fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    pub fn uptime_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn render(&self, snap: &Snapshot) -> String {
        let g = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let mut o = String::new();
        use phc_vm::telemetry::Counter::*;
        for (name, counter) in [
            ("phc_script_compiles_total", Script),
            ("phc_script_compilations_total", Unit),
            ("phc_function_compile_attempts_total", Function),
        ] {
            o.push_str(&format!(
                "# TYPE {name} counter\n{name} {}\n",
                counter.get()
            ));
        }
        o.push_str("# TYPE phc_script_cache_total counter\n");
        for (result, counter) in [("hit", Hit), ("miss", Miss), ("evict", Evict)] {
            o.push_str(&format!(
                "phc_script_cache_total{{result=\"{result}\"}} {}\n",
                counter.get()
            ));
        }
        o.push_str("# TYPE phc_sandbox_fs_ops_total counter\n");
        for (op, counter) in [("stat", Stat), ("open", Open)] {
            o.push_str(&format!(
                "phc_sandbox_fs_ops_total{{op=\"{op}\"}} {}\n",
                counter.get()
            ));
        }
        o.push_str("# TYPE phc_lock_wait_seconds_total counter\n");
        for (lock, counter) in [
            ("script_cache", CacheWaitNs),
            ("sandbox_roots", RootsWaitNs),
        ] {
            o.push_str(&format!(
                "phc_lock_wait_seconds_total{{lock=\"{lock}\"}} {}\n",
                counter.get() as f64 / 1e9
            ));
        }
        o.push_str("# TYPE phc_http_requests_total counter\n");
        for (class, count) in self.status.iter().enumerate().take(6).skip(1) {
            o.push_str(&format!(
                "phc_http_requests_total{{code=\"{class}xx\"}} {}\n",
                g(count)
            ));
        }
        o.push_str("# TYPE phc_http_request_duration_seconds histogram\n");
        for (i, b) in BUCKETS_MS.iter().enumerate() {
            o.push_str(&format!(
                "phc_http_request_duration_seconds_bucket{{le=\"{}\"}} {}\n",
                *b as f64 / 1000.0,
                g(&self.duration_buckets[i])
            ));
        }
        let count = g(&self.duration_count);
        o.push_str(&format!(
            "phc_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {count}\n"
        ));
        o.push_str(&format!(
            "phc_http_request_duration_seconds_sum {}\n",
            g(&self.duration_sum_us) as f64 / 1e6
        ));
        o.push_str(&format!(
            "phc_http_request_duration_seconds_count {count}\n"
        ));
        o.push_str(
            "# TYPE phc_stage_seconds_sum counter\n# TYPE phc_stage_seconds_count counter\n",
        );
        for (i, stage) in ["body_read", "queue", "materialize", "execution"]
            .iter()
            .enumerate()
        {
            o.push_str(&format!("phc_stage_seconds_sum{{stage=\"{stage}\"}} {}\nphc_stage_seconds_count{{stage=\"{stage}\"}} {}\n", g(&self.stages_us[i]) as f64 / 1e6, g(&self.stages_count[i])));
        }
        for (name, kind, v) in [
            #[cfg(feature = "ndx-ingress")]
            (
                "phc_ndx_ingress_rejections_total",
                "counter",
                g(&self.ingress_rejections),
            ),
            #[cfg(feature = "ndx-ingress")]
            (
                "phc_ndx_ingress_admission_nanoseconds_total",
                "counter",
                g(&self.ingress_admission_ns),
            ),
            #[cfg(feature = "ndx-ingress")]
            (
                "phc_ndx_ingress_disconnects_total",
                "counter",
                g(&self.ingress_disconnects),
            ),
            (
                "phc_pgsql_cancel_failures_total",
                "counter",
                phc_ext::pdo_driver::cancel_failure_count(),
            ),
            ("phc_request_timeouts_total", "counter", g(&self.timeouts)),
            (
                "phc_request_cancellations_total",
                "counter",
                g(&self.cancelled),
            ),
            (
                "phc_session_write_failures_total",
                "counter",
                phc_ext::session::write_failure_count(),
            ),
            (
                "phc_pgsql_reset_failures_total",
                "counter",
                phc_ext::pdo_driver::reset_failure_count(),
            ),
            (
                "phc_php_executions_total",
                "counter",
                g(&self.php_executions),
            ),
            ("phc_php_failures_total", "counter", g(&self.php_failures)),
            (
                "phc_php_engine_panics_total",
                "counter",
                g(&self.php_panics),
            ),
            ("phc_rejected_busy_total", "counter", g(&self.rejected_busy)),
            ("phc_rejected_rate_total", "counter", g(&self.rejected_rate)),
            ("phc_http_in_flight", "gauge", g(&self.in_flight)),
            (
                "phc_script_cache_entries",
                "gauge",
                snap.cached_scripts as u64,
            ),
            (
                "phc_script_cache_retained_bytes",
                "gauge",
                snap.retained_bytes,
            ),
            ("phc_php_threads", "gauge", snap.pool_size as u64),
            ("phc_php_threads_busy", "gauge", snap.pool_busy as u64),
            ("phc_php_queue_depth", "gauge", snap.pool_queued as u64),
            ("phc_pgsql_pool_idle", "gauge", snap.pg_idle as u64),
            ("phc_uptime_seconds", "gauge", self.uptime_secs()),
        ] {
            o.push_str(&format!("# TYPE {name} {kind}\n{name} {v}\n"));
        }
        o
    }
}
