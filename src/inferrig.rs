//! InferRig wire format, compatibility and source freshness for both views.
use crate::telemetry::Telemetry;
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use serde::{de::DeserializeOwned, Deserialize};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

const POLL_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    #[default]
    Loading,
    Ready,
    Offline,
    Invalid,
    Legacy,
}

#[derive(Default)]
pub struct InferrigState {
    pub charts: crate::charts::Charts,
    pub lifecycle: Option<Lifecycle>,
    pub profile: Option<NamedReference>,
    pub telemetry: Telemetry,
    pub status: Status,
}
impl InferrigState {
    pub fn warning(&self) -> Option<&'static str> {
        match self.status {
            Status::Loading => Some("CONNECTING"),
            Status::Invalid => Some("INVALID DATA"),
            Status::Offline => Some("INFERRIG OFFLINE"),
            _ if self.telemetry.host_stale && self.telemetry.inference_stale => Some("STALE DATA"),
            _ if self.telemetry.host_stale => Some("HOST STALE"),
            _ if self.telemetry.inference_stale => Some("AI STALE"),
            Status::Legacy => Some("LEGACY"),
            Status::Ready => None,
        }
    }
}

#[derive(Default, Deserialize)]
pub struct Lifecycle {
    pub state: String,
    #[serde(default, deserialize_with = "catalog_id")]
    pub active_model: Option<String>,
    #[serde(default, deserialize_with = "catalog_id")]
    pub active_profile: Option<String>,
    pub run_id: Option<String>,
}

// InferRig 1.x sends numeric IDs. Older versions sent strings.
pub(super) fn catalog_id<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Id {
        Numeric(u64),
        Legacy(String),
    }
    Ok(Option::<Id>::deserialize(d)?.and_then(|id| match id {
        Id::Numeric(0) => None,
        Id::Numeric(id) => Some(id.to_string()),
        Id::Legacy(id) => Some(id).filter(|s| !s.trim().is_empty()),
    }))
}

#[derive(Deserialize)]
pub struct Snapshot {
    pub profile: Option<NamedReference>,
    pub lifecycle: Lifecycle,
    model: Option<NamedReference>,
    pub telemetry: Telemetry,
}

#[derive(Deserialize)]
pub(super) struct NamedReference {
    pub name: String,
}

impl From<Snapshot> for InferrigState {
    fn from(mut snapshot: Snapshot) -> Self {
        if let Some(model) = snapshot.model.filter(|m| !m.name.trim().is_empty()) {
            snapshot.lifecycle.active_model = Some(model.name);
        }
        Self {
            charts: crate::charts::Charts::from_response(&snapshot.telemetry),
            lifecycle: Some(snapshot.lifecycle),
            profile: snapshot.profile,
            status: Status::Ready,
            telemetry: snapshot.telemetry,
        }
    }
}

#[derive(Default)]
struct Clock {
    last: Option<(DateTime<Utc>, Instant)>,
}
impl Clock {
    fn stalled(&mut self, at: Option<DateTime<Utc>>, now: Instant, limit: Duration) -> bool {
        let Some(at) = at else { return false };
        if let Some((prev, since)) = self.last {
            if at <= prev {
                return now.saturating_duration_since(since) >= limit;
            }
        }
        self.last = Some((at, now));
        false
    }
}
#[derive(Default)]
struct Freshness {
    run: Option<String>,
    host: Clock,
    ai: Clock,
}
impl Freshness {
    fn update(&mut self, t: &mut Telemetry, now: Instant) {
        if self.run != t.run_id {
            *self = Self {
                run: t.run_id.clone(),
                ..Self::default()
            };
        }
        let limit =
            Duration::from_secs_f64((t.interval_seconds.unwrap_or(5.) * 3.).clamp(10., 3600.));
        let ai = t.current.sampled_at;
        let host = t.current.host.sampled_at.or(ai);
        let latest = ai
            .into_iter()
            .chain(host)
            .chain(t.history.iter().filter_map(|s| s.sampled_at))
            .max();
        let behind = |at: Option<DateTime<Utc>>| {
            at.zip(latest)
                .is_some_and(|(a, b)| (b - a).num_seconds() >= limit.as_secs() as i64)
        };
        t.inference_stale = (self.ai.stalled(ai, now, limit) || behind(ai)) && t.error.is_empty();
        t.host_stale = (self.host.stalled(host, now, limit) || behind(host))
            && t.current.host.error.is_empty();
    }
}

pub fn base_url(raw: &str) -> Result<String> {
    let raw = raw.trim().trim_end_matches('/');
    let base = if raw.contains("://") {
        raw.to_owned()
    } else {
        let authority: ureq::http::uri::Authority = raw.parse()?;
        let port = if authority.port().is_none() {
            ":5577"
        } else {
            ""
        };
        format!("http://{authority}{port}")
    };
    let uri: ureq::http::Uri = base.parse()?;
    ensure!(
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri.host().is_some()
            && uri.query().is_none()
            && !base.contains('#'),
        "Invalid InferRig HTTP(S) base URL"
    );
    Ok(base)
}

fn get<T: DeserializeOwned>(agent: &ureq::Agent, url: String) -> Result<T> {
    let mut response = agent.get(&url).call()?;
    ensure!(
        response.status().is_success(),
        "InferRig returned {}",
        response.status()
    );
    let bytes = response
        .body_mut()
        .with_config()
        .limit(1024 * 1024)
        .read_to_vec()?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn log_error(endpoint: &'static str, error: &anyhow::Error) {
    static LAST: Mutex<Vec<(&str, Instant)>> = Mutex::new(Vec::new());
    let mut times = LAST.lock().unwrap();
    times.retain(|(_, t)| t.elapsed().as_secs() < 60);
    if !times.iter().any(|(name, _)| *name == endpoint) {
        eprintln!("InferRig /api/{endpoint}: {error:#}");
        times.push((endpoint, Instant::now()));
    }
}

pub(super) fn poll(agent: &ureq::Agent, url: &str) -> InferrigState {
    let error = match get::<Snapshot>(agent, format!("{url}/api/status-board")) {
        Ok(board) => return board.into(),
        Err(e) => e,
    };
    if !matches!(
        error.downcast_ref::<ureq::Error>(),
        Some(ureq::Error::StatusCode(404 | 405))
    ) {
        log_error("status-board", &error);
        let status = if error.is::<serde_json::Error>() {
            Status::Invalid
        } else {
            Status::Offline
        };
        return InferrigState {
            status,
            ..Default::default()
        };
    }
    let lifecycle = get::<Lifecycle>(agent, format!("{url}/api/state"))
        .inspect_err(|e| log_error("state", e))
        .ok();
    let mut telemetry = get::<Telemetry>(agent, format!("{url}/api/telemetry"))
        .inspect_err(|e| log_error("telemetry", e))
        .ok();
    if let Some((a, b)) = lifecycle
        .as_ref()
        .and_then(|l| l.run_id.as_ref())
        .zip(telemetry.as_ref().and_then(|t| t.run_id.as_ref()))
    {
        if a != b {
            telemetry = None;
        }
    }
    let status = if lifecycle.is_some() || telemetry.is_some() {
        Status::Legacy
    } else {
        Status::Offline
    };
    let telemetry = telemetry.unwrap_or_default();
    InferrigState {
        charts: crate::charts::Charts::from_response(&telemetry),
        lifecycle,
        telemetry,
        status,
        ..Default::default()
    }
}

pub struct Feed(Arc<Mutex<Arc<InferrigState>>>);
impl Feed {
    pub fn latest(&self) -> Arc<InferrigState> {
        self.0.lock().unwrap().clone()
    }
}

pub fn spawn_poll(url: String) -> Result<Feed> {
    let shared = Arc::new(Mutex::new(Arc::new(InferrigState::default())));
    let output = Arc::downgrade(&shared);
    std::thread::Builder::new()
        .name("inferrig-poll".into())
        .spawn(move || {
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(3)))
                .build()
                .into();
            let mut freshness = Freshness::default();
            while output.strong_count() > 0 {
                let start = Instant::now();
                let mut fresh = poll(&agent, &url);
                if matches!(fresh.status, Status::Ready | Status::Legacy) {
                    freshness.update(&mut fresh.telemetry, Instant::now());
                }
                if let Some(state) = output.upgrade() {
                    *state.lock().unwrap() = Arc::new(fresh);
                }
                std::thread::sleep(
                    POLL_INTERVAL
                        .saturating_sub(start.elapsed())
                        .max(Duration::from_millis(100)),
                );
            }
        })?;
    Ok(Feed(shared))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_model_prefers_launch_name() {
        let board: Snapshot = serde_json::from_str(r#"{"model":{"id":23,"name":"Qwen"},"lifecycle":{"active_model":23,"active_profile":42,"state":"ready"},"telemetry":{"requests_active":3}}"#).unwrap();
        assert_eq!(board.lifecycle.active_model.as_deref(), Some("23"));
        let state = InferrigState::from(board);
        assert_eq!(
            state.lifecycle.unwrap().active_model.as_deref(),
            Some("Qwen")
        );
        assert_eq!(state.telemetry.requests_active, Some(3));
    }

    #[test]
    fn preserves_https_and_validates_urls() {
        assert_eq!(base_url("localhost").unwrap(), "http://localhost:5577");
        assert_eq!(
            base_url("localhost:8080/").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            base_url("https://[::1]:8443/base/").unwrap(),
            "https://[::1]:8443/base"
        );
        assert!(base_url("ftp://server").is_err());
    }

    #[test]
    fn telemetry_failure_preserves_lifecycle() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for (path, status, body) in [
                ("status-board", "404 Not Found", ""),
                (
                    "state",
                    "200 OK",
                    r#"{"state":"ready","active_model":"модель"}"#,
                ),
                ("telemetry", "503 Unavailable", ""),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&socket).lines().map(|line| line.unwrap());
                assert!(lines
                    .next()
                    .unwrap()
                    .starts_with(&format!("GET /api/{path} ")));
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                }
                write!(
                    socket,
                    "HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                // A chunk boundary may fall inside a Unicode character.
                for byte in body.as_bytes() {
                    socket.write_all(&[b'1', 13, 10, *byte, 13, 10]).unwrap();
                }
                socket.write_all(b"0\r\n\r\n").unwrap();
            }
        });
        let state = poll(
            &ureq::Agent::config_builder().proxy(None).build().into(),
            &url,
        );
        server.join().unwrap();
        assert_eq!(
            state.lifecycle.unwrap().active_model.as_deref(),
            Some("модель")
        );
        assert!(state.telemetry.requests_active.is_none());
    }
}

#[test]
fn timestamps_expire_and_recover_independently() {
    let mut tracker = Freshness::default();
    let mut t: Telemetry = serde_json::from_str(
        r#"{"sampled_at":"2026-01-01T10:00:00Z","host":{"sampled_at":"2026-01-01T10:00:00Z"}}"#,
    )
    .unwrap();
    let start = Instant::now();
    tracker.update(&mut t, start);
    assert!(t.valid_inference() && t.valid_host());
    tracker.update(&mut t, start + Duration::from_secs(3600));
    assert!(!t.valid_inference() && !t.valid_host());
    t.current.host.sampled_at = Some(t.current.sampled_at.unwrap() + chrono::Duration::hours(1));
    tracker.update(&mut t, start + Duration::from_secs(3601));
    assert!(!t.valid_inference() && t.valid_host());
    t.current.sampled_at = t.current.host.sampled_at;
    tracker.update(&mut t, start + Duration::from_secs(3602));
    assert!(t.valid_inference() && t.valid_host());
}
#[test]
fn context_uses_one_source() {
    let t: Telemetry = serde_json::from_str(
        r#"{"context_current":1,"usage":{"context_current":99,"context_configured":100}}"#,
    )
    .unwrap();
    assert_eq!(t.context_pair(), (Some(99), Some(100)));
    assert!(serde_json::from_str::<Snapshot>("{}").is_err());
}
