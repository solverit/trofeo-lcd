//! One local collector. No sensor locks or OS queries in the renderer.
use crate::{
    cpu_freq, cpu_sensor::CpuSensor, foreground, gpu, gpu_amd, media, netdisk,
    SYSINFO_REFRESH_INTERVAL,
};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use sysinfo::System;

#[derive(Default, Clone, Copy)]
pub struct Gpu {
    pub frequency_mhz: Option<u16>,
    pub temperature_c: Option<i32>,
    pub power_w: Option<i32>,
    pub fan_rpm: Option<i32>,
    pub fps: Option<i32>,
}
#[derive(Default, Clone, Copy)]
pub struct Network {
    pub down_kib: f64,
    pub up_kib: f64,
}
#[derive(Default, Clone, Copy)]
pub struct Disk {
    pub read_mib: f64,
    pub write_mib: f64,
}
#[derive(Default, Clone, Copy)]
pub struct Readings {
    pub cpu_percent: f32,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub uptime_secs: u64,
    pub gpu: Gpu,
    pub gpu_percent: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub cpu_power: Option<f32>,
    pub cpu_mhz: Option<u32>,
    pub net: Network,
    pub disk: Option<Disk>,
    pub volume: Option<(f32, bool)>,
}
#[derive(Default, Clone)]
pub struct Snapshot {
    pub readings: Readings,
    pub high_load: bool,
    pub foreground: Option<String>,
}
fn high_load(previous: bool, pct: Option<f32>) -> bool {
    pct.is_some_and(|p| p > if previous { 45. } else { 50. })
}

pub struct GpuSource {
    load: Option<gpu::GpuMonitor>,
    hardware: gpu_amd::GpuAmdSensor,
}

impl GpuSource {
    pub fn new() -> Self {
        Self {
            load: gpu::GpuMonitor::new().ok(),
            hardware: gpu_amd::GpuAmdSensor::new(),
        }
    }
    pub fn sample(&mut self) -> (Option<f32>, Gpu) {
        let load = self.load.as_mut().and_then(|g| g.sample().ok());
        let d = self.hardware.sample();
        #[cfg(target_os = "linux")]
        let frequency_mhz = gpu::selected_device().and_then(|dev| {
            let clocks = std::fs::read_to_string(dev.join("pp_dpm_sclk")).ok()?;
            let active = clocks.lines().find(|line| line.trim_end().ends_with('*'))?;
            let mhz = active.split_whitespace().nth(1)?.to_ascii_lowercase();
            mhz.strip_suffix("mhz")?.parse().ok()
        });
        #[cfg(not(target_os = "linux"))]
        let frequency_mhz = None;
        (
            load,
            Gpu {
                frequency_mhz,
                temperature_c: d.temperature(),
                power_w: d.power_w,
                fan_rpm: d.fan_rpm,
                fps: d.fps,
            },
        )
    }
}

#[derive(Clone)]
pub struct Feed(Arc<Mutex<Snapshot>>);
impl Feed {
    pub fn latest(&self) -> Snapshot {
        self.0.lock().unwrap().clone()
    }
}

pub fn spawn(
    sensor: Arc<Mutex<CpuSensor>>,
    full: bool,
    media_enabled: bool,
    peak_secs: f64,
) -> std::io::Result<Feed> {
    let shared = Arc::new(Mutex::new(Snapshot::default()));
    let output = Arc::downgrade(&shared);
    std::thread::Builder::new()
        .name("system-sensors".into())
        .spawn(move || {
            let mut sys = System::new();
            let freq = full.then(cpu_freq::CpuFreq::new);
            let mut gpu = GpuSource::new();
            let mut io = netdisk::NetDiskMonitor::new(full);
            let volume = media_enabled
                .then(media::AudioMonitor::new)
                .and_then(Result::ok);
            let mut energy = None;
            let mut last = Instant::now();
            let mut net = Network::default();
            let mut busy = false;
            while output.strong_count() > 0 {
                let start = Instant::now();
                sys.refresh_cpu();
                sys.refresh_memory();
                let (down, up, disk) = io.sample();
                let decay = if peak_secs > 0. {
                    0.5_f64.powf(last.elapsed().as_secs_f64() / peak_secs)
                } else {
                    0.
                };
                last = Instant::now();
                net = Network {
                    down_kib: down.max(net.down_kib * decay),
                    up_kib: up.max(net.up_kib * decay),
                };
                let (cpu_temp, cpu_power) = {
                    let s = sensor.lock().expect("CPU sensor");
                    let end = s.energy_reading();
                    let power = s.watts_between(energy, end);
                    energy = end;
                    (s.get_temp_c(), power)
                };
                let (gpu_percent, gpu_data) = gpu.sample();
                busy = high_load(busy, gpu_percent);

                let readings = Readings {
                    cpu_percent: sys.global_cpu_info().cpu_usage(),
                    used_bytes: sys.used_memory(),
                    total_bytes: sys.total_memory(),
                    uptime_secs: System::uptime(),
                    gpu: gpu_data,
                    gpu_percent,
                    cpu_temp,
                    cpu_power,
                    cpu_mhz: freq.as_ref().and_then(|f| f.sample_mhz()),
                    net,
                    disk: disk.map(|(read_mib, write_mib)| Disk {
                        read_mib,
                        write_mib,
                    }),
                    volume: volume.as_ref().and_then(|v| v.sample().ok()),
                };
                let foreground = (busy && media_enabled)
                    .then(foreground::foreground_exe_name)
                    .flatten();
                if let Some(out) = output.upgrade() {
                    *out.lock().unwrap() = Snapshot {
                        readings,
                        foreground,
                        high_load: busy,
                    };
                }
                std::thread::sleep(SYSINFO_REFRESH_INTERVAL.saturating_sub(start.elapsed()));
            }
        })?;
    Ok(Feed(shared))
}
#[test]
fn load_threshold_has_hysteresis() {
    assert!(high_load(false, Some(51.)));
    assert!(high_load(true, Some(49.)));
    assert!(!high_load(true, Some(45.)));
    assert!(!high_load(true, None));
}
