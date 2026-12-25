//! Only configured names, a single fallback and internal categories are labels.
//! Workers transfer aggregated deltas with their normal result frame.
use super::{Failure, NdxPolicy};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt::Write, time::Duration};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct NdxMetrics(BTreeMap<String, [Totals; 2]>, [Histogram; 4]);

pub(super) type Stages = [Option<Duration>; 4];
const LIMITS_US: [u64; 8] = [50, 100, 500, 1000, 5000, 10000, 25000, 100000];
#[derive(Debug, Default, Serialize, Deserialize)]
struct Histogram {
    buckets: [u64; 9],
    seconds: f64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Totals {
    calls: u64,
    seconds: f64,
    failures: BTreeMap<String, u64>,
    ambiguous: u64,
}

impl NdxMetrics {
    pub(super) fn observe_stages(&mut self, stages: Stages) {
        for (h, sample) in self.1.iter_mut().zip(stages) {
            if let Some(duration) = sample {
                h.seconds += duration.as_secs_f64();
                h.buckets[LIMITS_US.partition_point(|&us| duration > Duration::from_micros(us))] +=
                    1;
            }
        }
    }

    pub(super) fn observe(
        &mut self,
        operation: &str,
        write: bool,
        elapsed: Duration,
        error: Option<&Failure>,
    ) {
        let t = &mut self.0.entry(operation.to_owned()).or_default()[usize::from(write)];
        t.calls += 1;
        t.seconds += elapsed.as_secs_f64();
        if let Some(e) = error {
            *t.failures.entry(e.category.into()).or_default() += 1;
            t.ambiguous += u64::from(write && e.ambiguous());
        }
    }

    pub fn merge(&mut self, worker: Self, policy: &NdxPolicy) {
        for (a, b) in self.1.iter_mut().zip(worker.1) {
            a.seconds += b.seconds;
            for (total, n) in a.buckets.iter_mut().zip(b.buckets) {
                *total += n;
            }
        }
        for (op, classes) in worker.0 {
            if op != "_unknown" && !policy.configured(&op) {
                continue;
            }
            for (a, b) in self.0.entry(op).or_default().iter_mut().zip(classes) {
                a.calls += b.calls;
                a.seconds += b.seconds;
                a.ambiguous += b.ambiguous;
                for (category, count) in b.failures {
                    if matches!(
                        category.as_str(),
                        "policy"
                            | "peer"
                            | "timeout"
                            | "transport"
                            | "protocol"
                            | "response_limit"
                            | "cancelled"
                            | "auth_denied"
                            | "unavailable"
                            | "limit"
                            | "rate_limited"
                            | "replay"
                    ) {
                        *a.failures.entry(category).or_default() += count;
                    }
                }
            }
        }
    }

    pub fn render(&self, out: &mut String) {
        let _ = writeln!(out, "# TYPE phc_ndx_stage_seconds histogram");
        for (stage, h) in ["connect", "identity", "call", "decode"]
            .iter()
            .zip(&self.1)
        {
            let mut count = 0;
            for (i, n) in h.buckets.iter().enumerate() {
                count += n;
                let le = LIMITS_US
                    .get(i)
                    .map_or_else(|| "+Inf".to_string(), |us| (*us as f64 / 1e6).to_string());
                let _ = writeln!(
                    out,
                    r#"phc_ndx_stage_seconds_bucket{{stage="{stage}",le="{le}"}} {count}"#
                );
            }
            let _ = writeln!(
                out,
                r#"phc_ndx_stage_seconds_count{{stage="{stage}"}} {count}"#
            );
            let _ = writeln!(
                out,
                r#"phc_ndx_stage_seconds_sum{{stage="{stage}"}} {}"#,
                h.seconds
            );
        }
        for (name, kind) in [
            ("calls_total", "counter"),
            ("call_duration_seconds", "summary"),
            ("call_failures_total", "counter"),
            ("ambiguous_writes_total", "counter"),
        ] {
            let _ = writeln!(out, "# TYPE phc_ndx_{name} {kind}");
            for (operation, classes) in &self.0 {
                for (class, t) in (1..=2).zip(classes) {
                    if t.calls == 0 {
                        continue;
                    }
                    let labels =
                        format!(r#"operation="{operation}",direction="outbound",class="C{class}""#);
                    match name {
                        "calls_total" => {
                            let _ = writeln!(out, "phc_ndx_{name}{{{labels}}} {}", t.calls);
                        }
                        "call_duration_seconds" => {
                            let _ = writeln!(out, "phc_ndx_{name}_sum{{{labels}}} {}", t.seconds);
                            let _ = writeln!(out, "phc_ndx_{name}_count{{{labels}}} {}", t.calls);
                        }
                        "call_failures_total" => {
                            for (category, n) in &t.failures {
                                let _ = writeln!(
                                    out,
                                    "phc_ndx_{name}{{{labels},category=\"{category}\"}} {n}"
                                );
                            }
                        }
                        _ if class == 2 => {
                            let _ = writeln!(out, "phc_ndx_{name}{{{labels}}} {}", t.ambiguous);
                        }
                        _ => (),
                    }
                }
            }
        }
    }
}
