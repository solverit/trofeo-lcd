//! Audio visualizer and system dashboard for the Trofeo LCD.
//!
//! Menampilkan:
//! - Bar EQ dari audio yang sedang diputar di komputer (loopback — bukan
//!   mikrofon). Diimplementasikan asli di **Windows** (WASAPI) dan **Linux**
//!   (PulseAudio/PipeWire) — lihat `src/audio.rs`; di OS lain dipakai sumber
//!   sintetis supaya kode tetap bisa di-compile & dites, bukan audio asli.
//! - Baris info: CPU usage, RAM used/total, uptime sistem, jam, tanggal.
//!
//! FPS bersifat **adaptif**: turun ke FPS idle (default 2) saat tidak ada
//! suara terdeteksi (hemat CPU — JPEG-encode + kirim USB jadi biaya CPU
//! terbesar di program ini), naik ke FPS aktif (default 15) begitu ada suara
//! lagi. Semua nilai ini + ambang batas "diam" bisa diatur lewat argumen
//! command-line — jalankan dengan `--help` untuk daftar lengkap.
//!
//! Tuning cepat lainnya ada di konstanta `NUM_BARS`, `FFT_SIZE`, dll di bawah.

#[cfg(target_os = "macos")]
mod amd_gpu_macos;
#[cfg(target_os = "macos")]
mod amd_pm_macos;
mod audio;
#[cfg(target_os = "macos")]
mod audio_macos;
mod background;
mod charts;
mod classic;
mod cli;
mod cpu_freq;
mod cpu_sensor;
mod dashboard;
mod deepcool;
mod foreground;
mod gpu;
mod gpu_amd;
mod grid;
mod inferrig;
mod media;
mod monitor;
mod netdisk;
mod openrgb_sync;
mod pawnio;
mod sensors;
mod settings;
#[cfg(target_os = "macos")]
mod smc_macos;
mod telemetry;

use chrono::Local;
use classic::{draw_bars, draw_game_dashboard, draw_idle_clock, draw_status_lines};
use cli::parse_args;
use dashboard::{draw_inference, Palette};
use rustfft::{num_complex::Complex32, FftPlanner};
use settings::View;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trofeo_lcd::{hotkey, png_save, Framebuffer, Resolution, Rotation, Screen};
#[cfg(test)]
use {
    classic::{classic_top, clock_scales},
    cli::{parse_args_from, DEFAULT_SILENCE_THRESHOLD},
    sensors::Readings,
    settings::{Profile, Theme},
};

/// Jumlah bar EQ yang digambar.
const NUM_BARS: usize = 48;
/// Ukuran window FFT (sample). Lebih besar = resolusi frekuensi lebih halus,
/// tapi window lebih lambat merespons (latensi lebih tinggi).
const FFT_SIZE: usize = 1024;
/// Rentang frekuensi yang dipetakan ke bar (Hz). Di luar ini diabaikan.
const FREQ_MIN: f32 = 40.0;
const FREQ_MAX: f32 = 16_000.0;

/// Skala teks status (dipakai baris CPU/GPU/NET/DISK/VOL & now-playing).
const STATUS_TEXT_SCALE: u32 = 3;
/// Kecepatan scroll teks "now playing" yang kepanjangan, dalam piksel/detik.
const MARQUEE_SPEED_PX_S: f32 = 45.0;
/// Jarak kosong antar pengulangan teks saat scroll (biar keliatan seperti
/// running text yang menyambung, bukan langsung mepet ke pengulangan berikutnya).
const MARQUEE_GAP: &str = "     ";

/// State scroll (marquee) untuk teks "now playing" yang kepanjangan buat muat
/// di lebar layar. Kalau judul lagu ganti, otomatis reset ke posisi awal —
/// dan kalau judulnya muat tanpa discroll, dia idle (offset selalu 0).
struct Marquee {
    text: String,
    offset_px: f32,
    last_tick: Instant,
}

impl Marquee {
    fn new() -> Self {
        Self {
            text: String::new(),
            offset_px: 0.0,
            last_tick: Instant::now(),
        }
    }

    fn draw(
        &mut self,
        fb: &mut Framebuffer,
        title: &str,
        clip: dashboard::Rect,
        scale: u32,
        color: (u8, u8, u8),
        centered: bool,
    ) {
        let y = clip.y;
        let (red, green, blue) = color;
        if self.tick(title, clip.w, scale) {
            let text = format!("{title}{MARQUEE_GAP}");
            let x = clip.x as i64 - self.offset_px as i64;
            for start in [x, x + Framebuffer::text_width(&text, scale) as i64] {
                fb.draw_text_clipped(
                    start,
                    y,
                    &text,
                    red,
                    green,
                    blue,
                    scale,
                    clip.x,
                    clip.x + clip.w,
                );
            }
        } else {
            let x = if centered {
                clip.x + clip.w.saturating_sub(Framebuffer::text_width(title, scale)) / 2
            } else {
                clip.x
            };
            fb.draw_text(x, y, title, red, green, blue, scale);
        }
    }

    /// Panggil tiap frame sebelum digambar, dengan teks yang mau ditampilkan
    /// sekarang (mis. judul lagu terbaru) dan lebar area yang tersedia untuk
    /// menampilkannya (piksel). Kembalikan `true` kalau perlu di-scroll
    /// (teks lebih lebar dari area), `false` kalau cukup digambar statis.
    ///
    /// `scale` ikut diteruskan karena yang ini juga dipakai untuk tanggal di
    /// portrait, yang skalanya berbeda dari baris status — lebar teks harus
    /// dihitung pada skala yang benar-benar dipakai untuk menggambarnya.
    fn tick(&mut self, current_text: &str, available_width: u32, scale: u32) -> bool {
        if current_text != self.text {
            self.text = current_text.to_string();
            self.offset_px = 0.0;
            self.last_tick = Instant::now();
        }

        let text_width = Framebuffer::text_width(&self.text, scale);
        if text_width <= available_width {
            self.offset_px = 0.0;
            return false;
        }

        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32().min(0.25);
        self.last_tick = now;

        let loop_text = format!("{}{}", self.text, MARQUEE_GAP);
        let loop_width = Framebuffer::text_width(&loop_text, scale).max(1) as f32;
        self.offset_px = (self.offset_px + MARQUEE_SPEED_PX_S * dt) % loop_width;
        true
    }
}

/// Seberapa sering info sistem (CPU/mem, lumayan mahal) di-refresh.
const SYSINFO_REFRESH_INTERVAL: Duration = Duration::from_millis(500);

fn is_portrait(rotation: Rotation) -> bool {
    matches!(rotation, Rotation::Deg90 | Rotation::Deg270)
}

/// Mode warna bar EQ: gradien default (hijau->kuning->merah berdasarkan
/// level), atau satu warna custom tetap (kecerahannya tetap mengikuti level
/// suara supaya dinamika visual tidak hilang).
#[derive(Clone, Copy, Debug)]
enum ColorMode {
    Default,
    Custom(u8, u8, u8),
}

/// Sembunyikan jendela konsol (`FreeConsole`) — jendela hilang, tapi
/// `stdout`/`stderr` TIDAK dialihkan ke file log (tidak ada file yang
/// ditulis). HARUS dipanggil sebelum `println!`/`eprintln!` pertama kali
/// dipakai di program ini, supaya Rust belum sempat "menghafal" handle
/// konsol lama (stdout/stderr di-cache lazy saat pertama dipakai, sebelum
/// itu masih bisa dialihkan).
#[cfg(windows)]
fn hide_console_window() -> anyhow::Result<()> {
    use windows::Win32::System::Console::FreeConsole;
    unsafe { FreeConsole()? };
    Ok(())
}

#[cfg(test)]
fn is_silent(samples: &[f32], threshold: f32) -> bool {
    !samples.iter().any(|&s| audio::audible(s, threshold))
}

fn main() -> anyhow::Result<()> {
    let config = parse_args()?;

    // HARUS di baris paling awal setelah parse_args — sebelum println!/
    // eprintln! apa pun lain di bawah ini (lihat dokumentasi fungsinya).
    #[cfg(windows)]
    if config.hide_console {
        hide_console_window()?;
    }
    #[cfg(not(windows))]
    if config.hide_console {
        eprintln!("PERINGATAN: --hide-console cuma berlaku di Windows, diabaikan di build ini.");
    }

    println!(
        "View {}, palette {:?}, audio {}, idle/active FPS {}/{}",
        config.view.name(),
        config.theme,
        if config.no_audio { "off" } else { "on" },
        config.idle_fps,
        config.active_fps
    );
    let mut screen = Screen::open(config.hid_rotate)?;
    let resolution = screen.resolution();
    println!(
        "Resolusi framebuffer: {}x{}",
        resolution.width, resolution.height
    );
    println!(
        "FPS: idle={:.1} aktif={:.1} (silence-threshold={} timeout={}ms)",
        config.idle_fps,
        config.active_fps,
        config.silence_threshold,
        config.silence_timeout.as_millis()
    );
    match config.color_mode {
        ColorMode::Default => println!("Warna: default (gradien hijau->kuning->merah)"),
        ColorMode::Custom(r, g, b) => {
            println!("Warna: custom #{r:02X}{g:02X}{b:02X} (kecerahan mengikuti level)")
        }
    }

    // Kalau --openrgb-device diberikan, warna di atas cuma dipakai sebagai
    // FALLBACK selama poller ini belum berhasil connect+baca warna pertama
    // kali (lihat src/openrgb_sync.rs untuk detail & batasannya).
    let openrgb_color: Option<openrgb_sync::SharedColor> =
        config.openrgb_device.as_ref().map(|d| {
            println!(
                "OpenRGB: sinkron aktif, cari device mengandung '{d}' (poll tiap {}ms)",
                config.openrgb_poll_ms
            );
            openrgb_sync::spawn(d.clone(), Duration::from_millis(config.openrgb_poll_ms))
        });

    let local = config.view.local();
    let show_media = !config.no_audio && config.view.multimedia();
    let show_peak =
        matches!(config.view, View::InferenceLocal(_)) && config.net_peak_half_life_secs > 0.;
    let sensors = if local || config.deepcool_enabled {
        let cpu = Arc::new(Mutex::new(cpu_sensor::CpuSensor::new()));
        let feed = local
            .then(|| {
                sensors::spawn(
                    cpu.clone(),
                    config.view.multimedia(),
                    show_media,
                    if show_peak {
                        config.net_peak_half_life_secs
                    } else {
                        0.
                    },
                )
            })
            .transpose()?;
        if config.deepcool_enabled {
            deepcool::spawn(
                cpu,
                feed.clone(),
                deepcool::Options {
                    update_ms: config.deepcool_update_ms,
                },
            );
        }
        feed
    } else {
        None
    };

    // Hotkey tangkapan layar LCD (global, default NONAKTIF — aktif hanya
    // kalau argumen --screenshot-key diberikan). Frame yang disimpan adalah
    // frame visualizer terakhir yang tampil di layar.
    let mut snap_hotkey: Option<hotkey::Hotkey> = None;
    if let Some((vk, label)) = config.screenshot_key {
        match hotkey::register(vk) {
            Ok(h) => {
                println!(
                    "Hotkey tangkapan layar: {} (global) — tekan untuk menyimpan frame LCD sebagai PNG ke Desktop",
                    label.to_uppercase()
                );
                snap_hotkey = Some(h);
            }
            Err(e) => eprintln!("PERINGATAN: hotkey tangkapan layar tidak aktif: {e}"),
        }
    }

    let audio_ring = (!config.no_audio)
        .then(|| audio::spawn_capture(config.silence_threshold))
        .transpose()?;

    // Background dimuat SEKALI di sini: decode + cover-crop + pencarian
    // quality JPEG_relative mahal (~1 detik), tidak boleh diulang tiap frame.
    let background = match config.background.as_deref().filter(|_| local) {
        None => None,
        Some(path) => {
            let portrait_res = Resolution::new(resolution.height, resolution.width);
            match background::load(path, resolution, portrait_res, config.background_dim) {
                Ok(bg) => {
                    println!(
                        "Background: {} (JPEG quality {}, dim {}%)",
                        bg.source(),
                        bg.quality(),
                        bg.dim_percent()
                    );
                    Some(bg)
                }
                Err(e) => {
                    // Gagal di sini lebih baik daripada gagal tiap frame —
                    // program tetap jalan dengan layar polos.
                    eprintln!("PERINGATAN: background tidak dipakai — {e}");
                    None
                }
            }
        }
    };
    // Quality 75 adalah default untuk layar polos; kalau ada background, pakai
    // quality yang sudah diverifikasi muat oleh `background::load`.
    let jpeg_quality = background
        .as_ref()
        .map_or(75, background::Background::quality);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    println!(
        "PERINGATAN: platform ini tidak punya jalur loopback audio, jadi bar EQ \
         memakai sumber sintetis (bukan audio asli) — lihat src/audio.rs."
    );

    let now_playing = show_media
        .then(media::spawn_now_playing_watcher)
        .transpose()?;
    let mut now_playing_marquee = Marquee::new();
    // Marquee terpisah untuk tanggal di portrait: state tidak boleh bercampur
    // dengan judul lagu yang juga sedang scroll.
    let mut date_marquee = Marquee::new();

    let inferrig_state = config
        .view
        .url()
        .map(|u| inferrig::spawn_poll(u.to_owned()))
        .transpose()?;

    let spectrum = show_media.then(|| {
        (
            FftPlanner::new().plan_fft_forward(FFT_SIZE),
            hann_window(FFT_SIZE),
            precompute_bar_bins(FFT_SIZE),
        )
    });

    let mut bar_heights = vec![0f32; NUM_BARS];
    let mut running_max: f32 = 1e-6;

    let mut fb = Framebuffer::try_new(config.rotation.canvas(resolution))?;

    // Kapan terakhir kali ada suara (bukan diam) terdeteksi. Diinisialisasi
    // ke "baru saja" supaya program mulai di `active_fps` (grace period
    // selama `silence_timeout`), bukan langsung nge-drop ke `idle_fps` kalau
    // kebetulan diam pas startup.
    let mut last_sound = Instant::now();

    // Anti-spam antar dua tangkapan layar berurutan (ms) — mencegah menyimpan
    // puluhan file saat tombol hotkey ditahan.
    let mut last_snap = Instant::now() - Duration::from_millis(500);

    loop {
        let frame_start = Instant::now();

        // Save the last logical canvas before device-specific rotation.
        if let Some(h) = &snap_hotkey {
            if hotkey::triggered(h.id) && last_snap.elapsed() >= Duration::from_millis(500) {
                png_save::save_async(&fb, "trofeo_lcd");
                last_snap = Instant::now();
            }
        }

        // 1) Ambil window audio terbaru, cek apakah lagi diam, & hitung spektrum.
        let samples = audio_ring
            .as_ref()
            .map(|ring| audio::take_latest(ring, FFT_SIZE));
        let detected = samples.as_ref().and_then(|(_, at)| *at);
        if let Some(at) = detected {
            last_sound = at;
        }
        let is_idle = audio_ring.is_none()
            || (detected.is_none() && last_sound.elapsed() >= config.silence_timeout);
        let target_fps = if is_idle {
            config.idle_fps
        } else {
            config.active_fps
        };
        let target_frame_time = trofeo_lcd::frame_interval(target_fps)?;

        if let (Some((samples, _)), Some((fft, hann, bar_bins))) = (&samples, &spectrum) {
            let bars = compute_bars(samples, hann, fft.as_ref(), bar_bins, &mut running_max);
            for (h, &target) in bar_heights.iter_mut().zip(bars.iter()) {
                if target > *h {
                    *h = target; // attack cepat
                } else {
                    *h = *h * 0.75 + target * 0.25; // decay lebih pelan
                }
            }
        }

        let snapshot = sensors
            .as_ref()
            .map(sensors::Feed::latest)
            .unwrap_or_default();
        let readings = snapshot.readings;
        let gaming_mode = snapshot.high_load;
        let now_playing_title = snapshot
            .foreground
            .or_else(|| now_playing.as_ref()?.lock().ok()?.clone());
        let now = Local::now();

        // 3) Gambar (pakai kembali framebuffer yang sama, cuma di-clear).
        // Saat lagi diam (idle) bar EQ nggak ada gunanya digambar rata
        // (isinya nol/decay ke bawah terus) — daripada layar kosong sia-sia,
        // area itu dipakai buat jam digital besar. Baris info kecil di atas
        // (`draw_status_lines`) tetap selalu tampil seperti biasa.
        // Warna efektif frame ini: kalau sinkron OpenRGB aktif DAN sudah
        // pernah berhasil baca warna sekali, pakai itu; kalau belum (baru
        // start / OpenRGB belum jalan / device belum ketemu), fallback ke
        // --color / default seperti biasa.
        let color_mode = match &openrgb_color {
            Some(shared) => match *shared.lock().unwrap() {
                Some((r, g, b)) => ColorMode::Custom(r, g, b),
                None => config.color_mode,
            },
            None => config.color_mode,
        };

        let canvas = &mut fb;
        if local {
            apply_background(canvas, background.as_ref(), is_portrait(config.rotation));
        }
        let palette = Palette::new(config.theme, color_mode);
        let ai = inferrig_state.as_ref().map(|state| state.latest());
        match &config.view {
            View::Classic => {
                if gaming_mode {
                    draw_game_dashboard(canvas, &readings, palette, config.rotation);
                } else if is_idle {
                    draw_idle_clock(
                        now,
                        canvas,
                        palette.clock(color_mode),
                        config.rotation,
                        &mut date_marquee,
                        background.as_ref(),
                    );
                } else {
                    draw_bars(canvas, &bar_heights, color_mode, config.rotation);
                }
                draw_status_lines(
                    canvas,
                    &readings,
                    now,
                    background.as_ref(),
                    now_playing_title.as_deref(),
                    &mut now_playing_marquee,
                    config.rotation,
                );
            }
            View::Grid => grid::draw(
                now,
                canvas,
                &readings,
                now_playing_title.as_deref(),
                &mut now_playing_marquee,
                color_mode,
                palette,
                config.rotation,
                &bar_heights,
            ),
            View::Monitor(_) => {
                monitor::draw(
                    canvas,
                    ai.as_deref(),
                    now.to_utc(),
                    &mut now_playing_marquee,
                    color_mode,
                );
            }
            View::InferenceLocal(_) => {
                draw_inference(
                    canvas,
                    &readings,
                    show_peak,
                    ai.as_deref(),
                    &mut now_playing_marquee,
                    palette,
                    config.rotation,
                );
            }
        }
        screen.present(&fb, jpeg_quality, config.rotation)?;

        // 5) Atur kecepatan biar mendekati `target_fps` saat ini (idle atau
        // aktif — bisa beda tiap iterasi), tanpa memaksa kalau memang lebih
        // lambat dari itu.
        let elapsed = frame_start.elapsed();
        if elapsed < target_frame_time {
            std::thread::sleep(target_frame_time - elapsed);
        }
    }
}

/// Jendela Hann standar (mengurangi spectral leakage sebelum FFT).
fn hann_window(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| {
            let x = (std::f32::consts::PI * i as f32 / (n - 1) as f32).sin();
            x * x
        })
        .collect()
}

/// Hitung rentang bin FFT `(bin_lo, bin_hi)` per bar, sekali saja saat startup
/// (dipanggil di luar loop utama). Sebelumnya ini dihitung ulang tiap frame
/// di dalam `compute_bars`, padahal hasilnya selalu sama selama `FFT_SIZE`
/// tidak berubah — termasuk dua panggilan `powf()` per bar (96 panggilan per
/// frame untuk `NUM_BARS = 48`) yang jadi sia-sia diulang di hot loop.
fn precompute_bar_bins(fft_size: usize) -> Vec<(usize, usize)> {
    let bin_hz = audio::SAMPLE_RATE as f32 / fft_size as f32;
    let nyquist_bin = fft_size / 2;

    (0..NUM_BARS)
        .map(|i| {
            let f_lo = FREQ_MIN * (FREQ_MAX / FREQ_MIN).powf(i as f32 / NUM_BARS as f32);
            let f_hi = FREQ_MIN * (FREQ_MAX / FREQ_MIN).powf((i + 1) as f32 / NUM_BARS as f32);
            let bin_lo = ((f_lo / bin_hz) as usize).min(nyquist_bin.saturating_sub(1));
            let bin_hi = (((f_hi / bin_hz) as usize) + 1).clamp(bin_lo + 1, nyquist_bin);
            (bin_lo, bin_hi)
        })
        .collect()
}

/// Windowing + FFT + bucketing logaritmik ke `NUM_BARS` (pakai `bar_bins` yang
/// sudah dihitung sekali di awal lewat `precompute_bar_bins`), dinormalisasi
/// 0..1 pakai auto-gain (`running_max` meluruh pelan, dipakai sebagai referensi).
fn compute_bars(
    samples: &[f32],
    hann: &[f32],
    fft: &dyn rustfft::Fft<f32>,
    bar_bins: &[(usize, usize)],
    running_max: &mut f32,
) -> Vec<f32> {
    let mut buf: Vec<Complex32> = samples
        .iter()
        .zip(hann.iter())
        .map(|(s, w)| Complex32::new(s * w, 0.0))
        .collect();
    fft.process(&mut buf);

    let n = buf.len();
    let nyquist_bin = n / 2;

    // Magnitude per bin (cuma butuh separuh pertama, sisanya cermin).
    let magnitudes: Vec<f32> = buf[..nyquist_bin].iter().map(|c| c.norm()).collect();

    let mut frame_max = 1e-6f32;
    let mut bars = vec![0f32; NUM_BARS];

    for (bar, &(bin_lo, bin_hi)) in bars.iter_mut().zip(bar_bins.iter()) {
        let mag = magnitudes[bin_lo..bin_hi]
            .iter()
            .fold(0f32, |acc, &m| acc.max(m));
        *bar = mag;
        frame_max = frame_max.max(mag);
    }

    // Auto-gain: naikkan referensi cepat kalau lebih keras, turunkan pelan
    // kalau makin pelan, supaya bar tetap kelihatan proporsional di volume apa pun.
    *running_max = if frame_max > *running_max {
        frame_max
    } else {
        *running_max * 0.98
    };
    let reference = running_max.max(1e-6);

    for bar in bars.iter_mut() {
        *bar = (*bar / reference).clamp(0.0, 1.0);
    }
    bars
}

/// Warna bar berdasarkan level (0.0-1.0) & `color_mode`:
/// - `Default`: gradien hijau (pelan) -> kuning -> merah (keras), seperti semula.
/// - `Custom(r, g, b)`: satu warna tetap, tapi kecerahannya tetap diskalakan
///   mengikuti level (dengan batas bawah supaya bar tidak pernah gelap total)
///   supaya dinamika visual EQ tidak hilang walau warnanya cuma satu.
fn level_color(level: f32, color_mode: ColorMode) -> (u8, u8, u8) {
    let level = level.clamp(0.0, 1.0);
    match color_mode {
        ColorMode::Default => {
            if level < 0.6 {
                let t = level / 0.6;
                ((0x20 as f32 + t * (0xE0 - 0x20) as f32) as u8, 0xE0, 0x30)
            } else {
                let t = (level - 0.6) / 0.4;
                (0xE0, (0xE0 as f32 * (1.0 - t)) as u8, 0x30)
            }
        }
        ColorMode::Custom(r, g, b) => {
            const MIN_BRIGHTNESS: f32 = 0.25;
            let factor = MIN_BRIGHTNESS + (1.0 - MIN_BRIGHTNESS) * level;
            (
                (r as f32 * factor) as u8,
                (g as f32 * factor) as u8,
                (b as f32 * factor) as u8,
            )
        }
    }
}

/// Isi framebuffer dengan background, atau layar polos kalau tidak ada.
///
/// Dipakai untuk framebuffer "dasar" (landscape maupun portrait) SEBELUM
/// digambar isinya dan sebelum rotasi — jadi background ikut terputar bersama
/// teks, persis seperti konten lainnya.
fn apply_background(
    fb: &mut Framebuffer,
    background: Option<&background::Background>,
    portrait: bool,
) {
    match background {
        Some(bg) => fb.as_bytes_mut().copy_from_slice(bg.pixels_for(portrait)),
        None => fb.clear(0x08, 0x08, 0x10),
    }
}

/// Skala teks terbesar di mana `text` masih muat dalam `max_width`, dibatasi
/// oleh `max_scale`.
///
/// Dipakai di mode portrait, yang lebarnya hanya 462 px. `text_width` tumbuh
/// linear dengan skala (`karakter * (GLYPH_WIDTH + 1) * scale`), jadi skalanya
/// bisa dihitung balik tanpa perlu tahu konstanta font-nya: advance per
/// karakter diambil dari pemanggilan `text_width` pada skala 1.
fn fit_text_scale(text: &str, max_width: u32, max_scale: u32) -> u32 {
    let chars = text.chars().count().max(1) as u32;
    let advance = Framebuffer::text_width("x", 1).max(1);
    let fit_by_width = max_width / (chars * advance);
    max_scale.min(fit_by_width).max(1)
}

/// Format frekuensi CPU: >= 1000 MHz tampil sebagai GHz 1 desimal
/// (mis. "4.9GHz"), di bawahnya tetap MHz ("950MHz"). Font bitmap ASCII
/// (menghindari karakter ° / non-ASCII apa pun).
fn format_freq_mhz(mhz: u32) -> String {
    if mhz >= 1000 {
        format!("{:.1}GHz", mhz as f32 / 1000.0)
    } else {
        format!("{mhz}MHz")
    }
}

/// Format uptime sistem (detik sejak boot) jadi `"HH:MM:SS"`, atau
/// `"NDHH:MM:SS"` (mis. `"3D02:15:07"`) kalau sudah lewat 1 hari.
fn format_uptime(total_secs: u64) -> String {
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3600;
    let minutes = (total_secs % 3600) / 60;
    let seconds = total_secs % 60;
    if days > 0 {
        format!("{}D{:02}:{:02}:{:02}", days, hours, minutes, seconds)
    } else {
        format!("{:02}:{:02}:{:02}", hours, minutes, seconds)
    }
}

#[cfg(test)]
mod dashboard_tests {
    use super::*;

    #[test]
    fn file_preferences_and_cli_precedence() {
        let defaults = parse_args_from(
            ["--config", "examples/grid.json"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap();
        assert_eq!(defaults.view, View::Grid);
        assert_eq!(defaults.theme, Theme::Standard);
        assert_eq!((defaults.idle_fps, defaults.active_fps), (2.0, 15.0));
        assert!(!defaults.no_audio && defaults.view.url().is_none());

        let args = [
            "--audio",
            "--idle-fps",
            "7",
            "--theme",
            "standard",
            "--config",
            "examples/inference.json",
        ];
        let c = parse_args_from(args.map(str::to_owned).into_iter()).unwrap();
        assert_eq!(c.view.name(), "local + AI");
        assert_eq!(c.theme, Theme::Standard);
        assert_eq!(c.idle_fps, 7.0);
        assert!(!c.no_audio);
        assert!(c.view.url().is_some());
        let monitor = parse_args_from(
            ["--config", "examples/monitor.json"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap();
        assert_eq!(
            (monitor.view.name(), monitor.theme),
            ("remote monitor", Theme::Monitor)
        );
        assert!(monitor.view.url().is_some() && monitor.no_audio);
        for flag in ["--classic", "--no-inferrig"] {
            let args = ["--config", "examples/inference.json", flag];
            assert!(parse_args_from(args.map(str::to_owned).into_iter())
                .unwrap()
                .view
                .url()
                .is_none());
        }
    }

    #[test]
    fn resolved_views_are_independent_of_connectivity() {
        let parse = |args: [&str; 3]| {
            parse_args_from(args.map(str::to_owned).into_iter())
                .unwrap()
                .view
        };
        assert_eq!(
            parse(["--config", "examples/monitor.json", "--no-inferrig"]),
            View::InferenceLocal(None)
        );
        assert_eq!(
            parse(["--config", "examples/monitor.json", "--classic"]),
            View::Classic
        );
        assert_eq!(
            View::resolve(Profile::Grid, Theme::Monitor, None),
            View::Grid
        );
        assert!(!View::Monitor("url".into()).local());
    }
    #[test]
    fn inference_defaults_to_monitor() {
        let config = parse_args_from(
            ["--config", "examples/inference.json"]
                .map(str::to_owned)
                .into_iter(),
        )
        .unwrap();
        assert_eq!(
            (config.view.name(), config.theme),
            ("remote monitor", Theme::Monitor)
        );
        assert!(config.view.url().is_some() && config.no_audio);
    }

    #[test]
    fn unknown_theme_is_rejected_by_config_and_cli() {
        assert!(serde_json::from_str::<settings::Settings>(r#"{"theme":"unknown"}"#).is_err());
        assert!(parse_args_from(["--theme", "unknown"].map(str::to_owned).into_iter()).is_err());
    }

    #[test]
    fn inference_panels_fill_the_canvas_with_and_without_ai() {
        for (w, h) in [(1280, 480), (1920, 462), (640, 172), (960, 320), (360, 360)] {
            for (w, h, portrait) in [(w, h, false), (h, w, true)] {
                for enabled in [false, true] {
                    let (system, ai) = dashboard::inference_layout(w, h, portrait, enabled);
                    let rects: Vec<_> = system.into_iter().chain(ai).collect();
                    assert_eq!(rects.len(), 4 + usize::from(enabled));
                    for (i, r) in rects.iter().enumerate() {
                        assert!(r.w > 0 && r.h > 0 && r.x + r.w <= w && r.y + r.h <= h);
                        for q in &rects[..i] {
                            assert!(
                                q.x + q.w <= r.x
                                    || r.x + r.w <= q.x
                                    || q.y + q.h <= r.y
                                    || r.y + r.h <= q.y
                            );
                        }
                    }
                    assert_eq!(rects.last().unwrap().y + rects.last().unwrap().h, h - 10);
                }
            }
        }
    }

    #[test]
    fn render_previews() {
        let gpu = sensors::Gpu {
            temperature_c: Some(51),
            power_w: Some(82),
            ..Default::default()
        };
        let readings = Readings {
            cpu_percent: 32.,
            used_bytes: 8192 * 1048576,
            total_bytes: 16384 * 1048576,
            uptime_secs: 1834,
            gpu,
            gpu_percent: Some(42.0),
            cpu_temp: Some(55.0),
            cpu_power: Some(65.0),
            cpu_mhz: Some(4200),
            net: sensors::Network {
                down_kib: 1024.,
                up_kib: 256.,
            },
            disk: Some(sensors::Disk {
                read_mib: 8.,
                write_mib: 1.2,
            }),
            volume: Some((70.0, false)),
        };
        let ai = inferrig::InferrigState {
            lifecycle: Some(inferrig::Lifecycle {
                state: "ready".into(),
                active_model: Some("Модель Qwen3-8B".into()),
                ..Default::default()
            }),
            telemetry: serde_json::from_str(
                r#"{"generation_tokens_per_second":42.7,
                "prompt_tokens_per_second":1289.4,"requests_active":2,"requests_queued":1,
                "host":{"gpu_memory":{"kind":"gtt","used_bytes":8589934592}}}"#,
            )
            .unwrap(),
            status: inferrig::Status::Ready,
            ..Default::default()
        };
        let dir = std::path::Path::new("target/dashboard-previews");
        std::fs::create_dir_all(dir).unwrap();
        for (w, h) in [(1280, 480), (1920, 462), (640, 172), (360, 360)] {
            for (w, h, rotation, orientation) in [
                (w, h, Rotation::Deg0, "landscape"),
                (h, w, Rotation::Deg90, "portrait"),
            ] {
                for profile in ["grid", "inference"] {
                    let color = ColorMode::Default;
                    let palette = Palette::new(Theme::Standard, color);
                    let mut fb = Framebuffer::new(Resolution::new(w, h));
                    let mut marquee = Marquee::new();
                    if profile == "grid" {
                        let bars = std::array::from_fn::<_, NUM_BARS, _>(|i| {
                            (i as f32 * 0.21).sin().abs()
                        });
                        grid::draw(
                            Local::now(),
                            &mut fb,
                            &readings,
                            Some("Now playing"),
                            &mut marquee,
                            color,
                            palette,
                            rotation,
                            &bars,
                        );
                    } else {
                        draw_inference(
                            &mut fb,
                            &readings,
                            true,
                            Some(&ai),
                            &mut marquee,
                            palette,
                            rotation,
                        );
                    }
                    assert!(fb.as_bytes().as_chunks::<3>().0.contains(&[
                        palette.value_color.0,
                        palette.value_color.1,
                        palette.value_color.2
                    ]));
                    std::fs::write(
                        dir.join(format!("{profile}-{orientation}-{w}x{h}.png")),
                        png_save::encode(&fb),
                    )
                    .unwrap();
                }
            }
        }
    }
}

#[cfg(test)]
mod rendering_tests {
    use super::*;

    #[test]
    fn classic_background_native_panel() {
        let res = Resolution::new(1280, 480);
        let bg = background::load(
            std::path::Path::new("tests/fixtures/baseline_420.jpg"),
            res,
            Resolution::new(480, 1280),
            15,
        )
        .unwrap();
        let mut fb = Framebuffer::new(res);
        apply_background(&mut fb, Some(&bg), false);
        draw_idle_clock(
            Local::now(),
            &mut fb,
            (255, 255, 255),
            Rotation::Deg0,
            &mut Marquee::new(),
            Some(&bg),
        );
    }
    #[test]
    fn sound_between_frames_is_seen_once() {
        let ring = audio::SharedRing::default();
        audio::push_mono_samples(
            &ring,
            std::iter::repeat_n(0.5, 4410).chain(std::iter::repeat_n(0., 17640)),
        );
        let (window, at) = audio::take_latest(&ring, FFT_SIZE);
        assert!(is_silent(&window, DEFAULT_SILENCE_THRESHOLD));
        assert!(at.is_some());
        assert!(audio::take_latest(&ring, FFT_SIZE).1.is_none());
    }
    #[test]
    fn audio_expires() {
        let ring = audio::SharedRing::default();
        audio::push_mono_samples(&ring, [0.25; FFT_SIZE].into_iter());
        assert!(!is_silent(
            &audio::take_latest(&ring, FFT_SIZE).0,
            DEFAULT_SILENCE_THRESHOLD
        ));

        assert!(is_silent(
            &audio::take_latest(&ring, FFT_SIZE).0,
            DEFAULT_SILENCE_THRESHOLD
        ));
    }
    #[test]
    fn small_clock_fits_panel() {
        for (w, h) in [(640, 172), (360, 360), (172, 640), (1280, 480), (1920, 462)] {
            let height = h - classic_top(w) - 10;
            let (time, date, gap) =
                clock_scales(w, height, "00:00:00", "Wednesday, 30 September 2026");
            assert!(Framebuffer::text_width("00:00:00", time) <= w - 16);
            assert!(
                Framebuffer::text_height(time) + Framebuffer::text_height(date) + gap <= height
            );
        }
    }

    #[test]
    fn silence_limits() {
        for value in ["NaN", "inf", "-0.1", "1.1"] {
            assert!(parse_args_from(
                ["--silence-threshold", value]
                    .map(str::to_owned)
                    .into_iter()
            )
            .is_err());
        }
        assert!(is_silent(&[0.], 0.));
        assert!(!is_silent(&[-0.1], 0.));
    }
}
