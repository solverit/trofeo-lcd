//! Telemetry shared by the two InferRig views and chart projection.
use chrono::{DateTime, Utc};
use serde::Deserialize;
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Telemetry {
    #[serde(default, deserialize_with = "history_minutes")]
    history_minutes: Option<u8>,
    pub interval_seconds: Option<f64>,
    pub run_id: Option<String>,
    pub prompt_tokens_per_second: Option<f64>,
    pub requests_active: Option<u64>,
    pub requests_queued: Option<u64>,
    #[serde(skip)]
    pub inference_stale: bool,
    #[serde(skip)]
    pub host_stale: bool,
    #[serde(flatten)]
    pub current: Sample,
    pub history: Vec<Sample>,
    pub run_started_at: Option<DateTime<Utc>>,
    #[serde(flatten)]
    pub context: Context,
    pub usage: Context,
    pub error: String,
}

#[derive(Default, Deserialize)]
pub struct Context {
    pub context_current: Option<u64>,
    pub context_configured: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Sample {
    pub sampled_at: Option<DateTime<Utc>>,
    pub generation_tokens_per_second: Option<f64>,
    pub host: Host,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Host {
    pub sampled_at: Option<DateTime<Utc>>,
    pub error: String,
    pub gpu: Processor,
    pub cpu: Processor,
    pub gpu_memory: Memory,
    pub memory: Memory,
    pub apu_power_watts: Option<f64>,
    pub network_rx_bytes_per_second: Option<f64>,
    pub network_tx_bytes_per_second: Option<f64>,
}

#[derive(Default, Deserialize)]
pub struct Processor {
    pub utilization_percent: Option<f64>,
    pub temperature_c: Option<f64>,
}

#[derive(Default, Deserialize)]
pub struct Memory {
    pub used_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub budget_bytes: Option<u64>,
    pub kind: Option<String>,
}

fn history_minutes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
    match u8::deserialize(d)? {
        n @ (1 | 3 | 5 | 10 | 15 | 20 | 25) => Ok(Some(n)),
        _ => Err(serde::de::Error::custom(
            "unsupported telemetry.history_minutes",
        )),
    }
}

impl Telemetry {
    // Pre-window servers always returned one minute.
    pub fn minutes(&self) -> u8 {
        self.history_minutes.unwrap_or(1)
    }
    pub fn valid_inference(&self) -> bool {
        self.error.is_empty() && !self.inference_stale
    }
    pub fn valid_host(&self) -> bool {
        self.current.host.error.is_empty() && !self.host_stale
    }
    pub fn context_pair(&self) -> (Option<u64>, Option<u64>) {
        let first = &self.context;
        let alternate = &self.usage;
        let source = if (first.context_current.is_none() || first.context_configured.is_none())
            && ((alternate.context_current.is_some() && alternate.context_configured.is_some())
                || (first.context_current.is_none() && first.context_configured.is_none()))
        {
            alternate
        } else {
            first
        };
        (source.context_current, source.context_configured)
    }
}
