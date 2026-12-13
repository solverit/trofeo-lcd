//! One immutable projection of the current server response, shared by all eight charts.
use crate::telemetry::{Sample, Telemetry};

pub const BINS: usize = 24;

#[derive(Clone, Copy, PartialEq)]
pub enum Metric {
    Speed,
    Gpu,
    VideoMemory,
    Temp,
    Power,
    Cpu,
    Ram,
    Net,
}
use Metric::*;
pub const METRICS: [Metric; 8] = [Speed, Gpu, VideoMemory, Temp, Power, Cpu, Ram, Net];
pub const GIB: f64 = 1073741824.0;

impl Metric {
    pub fn value(self, sample: &Sample) -> Option<f64> {
        let host = &sample.host;
        match self {
            Speed => sample.generation_tokens_per_second,
            Gpu => host.gpu.utilization_percent,
            VideoMemory => host.gpu_memory.used_bytes.map(|n| n as f64 / GIB),
            Temp => host.gpu.temperature_c,
            Power => host.apu_power_watts,
            Cpu => host.cpu.utilization_percent,
            Ram => host.memory.used_bytes.map(|n| n as f64 / GIB),
            Net => Some(host.network_rx_bytes_per_second? + host.network_tx_bytes_per_second?),
        }
    }
}

#[derive(Default)]
pub struct Charts([[Option<f64>; BINS]; METRICS.len()]);

impl Charts {
    pub fn bins(&self, metric: Metric) -> &[Option<f64>; BINS] {
        &self.0[metric as usize]
    }

    pub fn from_response(t: &Telemetry) -> Self {
        let mut charts = Self::default();
        let Some(end) = t.history.iter().rev().find_map(|s| s.sampled_at) else {
            return charts;
        };
        let window = chrono::Duration::minutes(i64::from(t.minutes()));
        let span = window.num_nanoseconds().unwrap() as u64;
        // The API orders raw points oldest first. A later valid reading replaces
        // only that metric in the same slot. Never fill gaps from current values.
        for point in &t.history {
            let Some(at) = point.sampled_at else { continue };
            let age = end - at;
            if age < chrono::Duration::zero() || age > window {
                continue;
            }
            let offset = span - age.num_nanoseconds().unwrap() as u64;
            let col = ((offset * BINS as u64 / span) as usize).min(BINS - 1);
            for metric in METRICS {
                if metric != Speed && !point.host.error.is_empty() {
                    continue;
                }
                if let Some(value) = metric.value(point) {
                    charts.0[metric as usize][col] = Some(value);
                }
            }
        }
        charts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration, Utc};
    use serde_json::json;

    #[test]
    fn selectable_windows_are_inclusive_and_never_merged() {
        let end: DateTime<Utc> = "2026-01-01T12:25:00Z".parse().unwrap();
        for minutes in [1, 5, 25, 3, 10, 15, 20] {
            let start = end - Duration::minutes(minutes);
            let mut t:Telemetry=serde_json::from_value(json!({
                "history_minutes":minutes,"sampled_at":end+Duration::minutes(2),
                "history":[
                    {"sampled_at":start-Duration::nanoseconds(1),"generation_tokens_per_second":9},
                    {"sampled_at":start,"host":{"cpu":{"utilization_percent":11}}},
                    {"sampled_at":start+Duration::seconds(minutes*30),"generation_tokens_per_second":7},
                    {"sampled_at":end,"generation_tokens_per_second":12}]
            })).unwrap();
            let c = Charts::from_response(&t);
            assert_eq!(c.bins(Cpu)[0], Some(11.));
            assert_eq!(c.bins(Speed)[0], None);
            assert_eq!(c.bins(Speed)[12], Some(7.));
            assert_eq!(c.bins(Speed)[23], Some(12.));
            assert_eq!(c.bins(Speed).iter().flatten().count(), 2);
            t.history.clear();
            assert!(Charts::from_response(&t)
                .bins(Speed)
                .iter()
                .all(Option::is_none));
        }
    }

    #[test]
    fn short_history_does_not_stretch_and_metrics_keep_their_own_gaps() {
        let t:Telemetry=serde_json::from_value(json!({"history_minutes":5,
            "history":[
                {"sampled_at":"2026-01-01T00:00:00Z","generation_tokens_per_second":1,"host":{"cpu":{"utilization_percent":1}}},
                {"sampled_at":"2026-01-01T00:00:05Z","generation_tokens_per_second":2,"host":{"error":"down","cpu":{"utilization_percent":9}}}
            ]})).unwrap();
        let c = Charts::from_response(&t);
        assert!(c.bins(Speed)[..23].iter().all(Option::is_none));
        assert_eq!(c.bins(Speed)[23], Some(2.));
        assert_eq!(c.bins(Cpu)[23], Some(1.));
    }
}
