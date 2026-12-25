//! Describe the configured isolation boundary without probing or creating a worker.
use crate::config::{AppConfig, Backend};
use serde::Serialize;
use std::fmt::Write;

#[derive(Debug, Serialize)]
pub struct SupervisionGuarantee {
    pub backend: &'static str,
    pub platform: &'static str,
    pub enforcement: &'static str,
    pub memory_limit_bytes: u64,
    pub php_stack_bytes: u64,
    pub description: &'static str,
}

impl AppConfig {
    pub fn guarantee(&self) -> SupervisionGuarantee {
        SupervisionGuarantee::for_platform(self, std::env::consts::OS)
    }
}

impl SupervisionGuarantee {
    fn for_platform(cfg: &AppConfig, platform: &'static str) -> Self {
        let (enforcement, description) = match (cfg.runtime.backend, platform) {
            (Backend::Threads, _) => (
                "none",
                "In-process threads with VM quotas and no OS process memory isolation",
            ),
            (Backend::Supervised, "linux") => {
                ("cgroup_v2", "Kernel memory.max and cgroup.kill per slot")
            }
            (Backend::Supervised, "openbsd") => (
                "rlimit_data",
                "Kernel RLIMIT_DATA process data limit and per-slot process groups",
            ),
            (Backend::Supervised, "macos") => (
                "rss_watchdog",
                "Reactive RSS sampling and per-slot process groups. Darwin does not enforce RLIMIT_DATA or RLIMIT_AS hard caps. Short spikes may exceed the threshold before reaping.",
            ),
            _ => ("none", "Supervised execution is unavailable"),
        };
        Self {
            backend: if cfg.is_supervised() {
                "supervised"
            } else {
                "threads"
            },
            platform,
            enforcement,
            description,
            memory_limit_bytes: if enforcement == "none" {
                0
            } else {
                (cfg.supervision.memory_mb as u64) << 20
            },
            php_stack_bytes: (cfg.runtime.php_stack_mb as u64) << 20,
        }
    }

    pub(crate) fn render(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "# TYPE phc_supervision_info gauge\nphc_supervision_info{{backend=\"{}\",platform=\"{}\",enforcement=\"{}\"}} 1",
            self.backend, self.platform, self.enforcement
        );
        for (name, value) in [
            (
                "phc_supervision_memory_limit_bytes",
                self.memory_limit_bytes,
            ),
            ("phc_runtime_php_stack_bytes", self.php_stack_bytes),
        ] {
            let _ = writeln!(out, "# TYPE {name} gauge\n{name} {value}");
        }
    }
}

#[test]
fn platform_contracts() {
    let mut cfg = AppConfig::default();
    for (platform, label) in [
        ("linux", "cgroup_v2"),
        ("openbsd", "rlimit_data"),
        ("macos", "rss_watchdog"),
    ] {
        cfg.runtime.backend = Backend::Threads;
        let threads = SupervisionGuarantee::for_platform(&cfg, platform);
        assert_eq!(threads.enforcement, "none");
        assert_eq!(threads.memory_limit_bytes, 0);
        cfg.runtime.backend = Backend::Supervised;
        let supervised = SupervisionGuarantee::for_platform(&cfg, platform);
        let mut text = String::new();
        supervised.render(&mut text);
        assert!(text.contains(&format!("phc_supervision_info{{backend=\"supervised\",platform=\"{platform}\",enforcement=\"{label}\"}} 1")));
        assert!(text.contains("phc_supervision_memory_limit_bytes 268435456\n"));
        assert!(text.contains("phc_runtime_php_stack_bytes 4194304\n"));
        if platform == "macos" {
            assert!(supervised.description.contains("Short spikes"));
        }
    }
}
